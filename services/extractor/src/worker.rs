//! The worker loop: claims queued runs and drives each one to its terminal state.

use std::sync::Arc;
use std::time::Duration;

use extractor_blob_store::BlobStore;
use extractor_core::ExtractorConfig;
use extractor_eventing::{
    Completion, QueuedRun, RenderBus, cancel_run, cancellation_requested, claim_queued_run,
    renew_lease,
};
use extractor_safe_fetch::SafeFetcher;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::memory::MemoryBudget;
use crate::pipeline::count_completion;
use crate::{
    AdmissionController, AdmissionPermit, PeerBlobs, ProcessError, StoreGate, process_run,
};

/// Name under which this service leases runs.
const CLAIMED_BY: &str = "extractor";
/// How often the worker looks for a cancel of a run in progress.
const CANCEL_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Everything a run needs from the process.
#[derive(Debug, Clone)]
pub struct Worker {
    /// Owned schema pool.
    pub pool: sqlx::PgPool,
    /// Bounded network retrieval.
    pub fetcher: SafeFetcher,
    /// The extractor's own artifact store.
    pub store: BlobStore,
    /// The stores of the services that may send blobs, read only.
    pub peers: PeerBlobs,
    /// Render requests to the browser worker.
    pub bus: RenderBus,
    /// Shutdown gate of the process.
    pub admission: AdmissionController,
    /// The memory of all parsers. It belongs to the process and not to one call of [`Worker::run`]:
    /// a parser thread cannot be stopped, so it can outlive the call that started it.
    pub memory: MemoryBudget,
    /// Keeps the erasure of files away from the runs in progress.
    pub gate: StoreGate,
    /// Validated process configuration.
    pub config: ExtractorConfig,
}

impl Worker {
    /// Claims and processes runs until `cancellation` fires, at most
    /// `worker.max_parallel_runs` at the same time, then waits for the runs in progress.
    ///
    /// # Errors
    ///
    /// Returns the first [`ProcessError`] when a claim or a run fails for an infrastructure reason.
    /// The other runs may still finish within the shutdown grace period.
    pub async fn run(self, cancellation: CancellationToken) -> Result<(), ProcessError> {
        let grace = Duration::from_secs(self.config.shutdown.grace_seconds);
        let worker = Arc::new(self);
        let mut runs = JoinSet::new();
        let result = worker.claim_until(&cancellation, &mut runs).await;
        if result.is_err() {
            // No shutdown runs yet, so nothing else bounds this wait.
            let _ = tokio::time::timeout(grace, drain(&mut runs)).await;
            return result;
        }
        drain(&mut runs).await
    }

    async fn claim_until(
        self: &Arc<Self>,
        cancellation: &CancellationToken,
        runs: &mut JoinSet<Result<(), ProcessError>>,
    ) -> Result<(), ProcessError> {
        let limit = self.config.worker.max_parallel_runs;
        let mut interval =
            tokio::time::interval(Duration::from_millis(self.config.bus.poll_interval_ms));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                () = cancellation.cancelled() => return Ok(()),
                // cancel-safe: `join_next` removes a run only when it returns it.
                Some(finished) = runs.join_next() => finished??,
                _ = interval.tick(), if runs.len() < limit => {
                    while runs.len() < limit {
                        let Ok(permit) = self.admission.try_admit() else {
                            return Ok(());
                        };
                        let Some(run) = self.claim().await? else {
                            break;
                        };
                        let worker = Arc::clone(self);
                        runs.spawn(async move { worker.process(permit, &run).await });
                    }
                }
            }
        }
    }

    async fn claim(&self) -> Result<Option<QueuedRun>, ProcessError> {
        Ok(claim_queued_run(
            &self.pool,
            CLAIMED_BY,
            self.config.bus.worker_lease_seconds,
            self.config.bus.max_event_bytes,
        )
        .await?)
    }

    /// Runs one claimed run until it ends, its owner cancels it, or shutdown gives it up. A run that
    /// is given up keeps its lease and is claimed again after it expires.
    async fn process(&self, permit: AdmissionPermit, run: &QueuedRun) -> Result<(), ProcessError> {
        let _storing = self.gate.storing().await;
        if cancellation_requested(&self.pool, run.run_id).await? {
            return self.end_cancelled(run).await;
        }
        let forced = permit.cancellation_token();
        // The branch drops the work of the run, and only then is the run reported as cancelled.
        tokio::select! {
            biased;
            () = forced.cancelled() => return Ok(()),
            never = self.keep_lease(run) => match never {},
            () = self.cancelled(run) => {}
            result = Box::pin(process_run(
                &self.pool,
                &self.fetcher,
                &self.store,
                &self.peers,
                &self.config.parser,
                &self.config.pdf,
                &self.config.providers,
                &self.config.render,
                &self.config.youtube,
                &self.bus,
                &self.memory,
                run,
            )) => return result,
        }
        self.end_cancelled(run).await
    }

    async fn end_cancelled(&self, run: &QueuedRun) -> Result<(), ProcessError> {
        if cancel_run(&self.pool, run.run_id).await? == Completion::Applied {
            tracing::info!(run_id = %run.run_id, "run cancelled");
            count_completion(Completion::Cancelled);
        }
        Ok(())
    }

    /// Returns when the owner of `run` has asked to cancel it.
    async fn cancelled(&self, run: &QueuedRun) {
        loop {
            tokio::time::sleep(CANCEL_POLL_INTERVAL).await;
            match cancellation_requested(&self.pool, run.run_id).await {
                Ok(true) => return,
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(run_id = %run.run_id, error = %error, "cancel check failed");
                }
            }
        }
    }

    /// Renews the lease of `run` three times per lease period. A run can outlive one period: it may
    /// wait for memory, for the browser or for a second fetch. Without this another slot of the
    /// same worker would start it again.
    async fn keep_lease(&self, run: &QueuedRun) -> std::convert::Infallible {
        let seconds = self.config.bus.worker_lease_seconds;
        let period = Duration::from_secs(u64::from(seconds.unsigned_abs())) / 3;
        loop {
            tokio::time::sleep(period).await;
            match renew_lease(&self.pool, run.run_id, CLAIMED_BY, seconds).await {
                Ok(true) => {}
                // The run has ended; only work after its result, such as archival, is left.
                Ok(false) => std::future::pending::<()>().await,
                Err(error) => {
                    tracing::warn!(run_id = %run.run_id, error = %error, "lease renewal failed");
                }
            }
        }
    }
}

/// Waits for every run and returns the first failure.
async fn drain(runs: &mut JoinSet<Result<(), ProcessError>>) -> Result<(), ProcessError> {
    let mut first = Ok(());
    while let Some(finished) = runs.join_next().await {
        let finished = finished.map_err(ProcessError::from).flatten();
        if first.is_ok() {
            first = finished;
        }
    }
    first
}
