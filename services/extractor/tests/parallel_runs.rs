//! The worker runs several captures at once, within its limits, and never the same one twice.
#![allow(
    clippy::large_futures,
    reason = "each hermetic scenario holds one full resource set per test future"
)]

use std::sync::Arc;
use std::time::Duration;

use async_nats::jetstream;
use extractor_blob_store::BlobStore;
use extractor_core::ExtractorConfig;
use extractor_eventing::RenderBus;
use extractor_persistence::test_support::TestDatabase;
use extractor_safe_fetch::SafeFetcher;
use extractor_service::{
    AdmissionController, MemoryBudget, PeerBlobs, ProcessError, REMOVAL_ROUTE, RunMemory,
    StoreGate, Worker, library_router,
};
use extractor_test_support::{ScriptedResponse, ScriptedServer, TemporaryBlobRoot};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt as _;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const PATIENCE: Duration = Duration::from_secs(10);
const PAGE: &[u8] = b"<!doctype html><html><head><title>Raven</title></head><body><article>\
    <h1>Raven</h1><p>The raven flies over the town each morning and tells its keeper in the \
    evening everything that it saw and heard on the square and at the river.</p></article>\
    </body></html>";

/// One worker against its own database and a scripted page server.
struct Fixture {
    database: TestDatabase,
    _root: TemporaryBlobRoot,
    server: ScriptedServer,
    cancellation: CancellationToken,
    worker: Worker,
}

impl Fixture {
    async fn create(responses: Vec<ScriptedResponse>) -> Result<Self, Box<dyn std::error::Error>> {
        let server = ScriptedServer::start(responses).await?;
        let database = TestDatabase::create().await?;
        let root = TemporaryBlobRoot::create().await?;
        let store = BlobStore::new(root.path());
        let mut config = ExtractorConfig::built_in(root.path());
        config.fetch.allowed_ports = vec![server.port()];
        config.bus.poll_interval_ms = 10;
        let worker = Worker {
            pool: database.database.pool().clone(),
            fetcher: SafeFetcher::new_for_test(config.fetch.clone(), store.clone())?,
            store,
            peers: PeerBlobs::new(&config.blobs)?,
            bus: RenderBus::new(
                jetstream::new(async_nats::connect(&nats_url()).await?),
                true,
            ),
            admission: AdmissionController::new(),
            memory: MemoryBudget::new(config.worker.memory_budget_bytes),
            gate: StoreGate::default(),
            config,
        };
        Ok(Self {
            database,
            _root: root,
            server,
            cancellation: CancellationToken::new(),
            worker,
        })
    }

    async fn queue(&self, pages: usize) -> Result<(), sqlx::Error> {
        for page in 0..pages {
            let address = self
                .server
                .uri(&format!("/page/{page}"))
                .replace("127.0.0.1", "localhost");
            queue_direct(&self.worker.pool, &address).await?;
        }
        Ok(())
    }

    fn start(&self) -> JoinHandle<Result<(), ProcessError>> {
        tokio::spawn(self.worker.clone().run(self.cancellation.clone()))
    }

    async fn count(&self, status: &str) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar("select count(*) from extractor.extraction_runs where status = $1")
            .bind(status)
            .fetch_one(&self.worker.pool)
            .await
    }

    async fn wait_for(&self, status: &str, expected: i64) -> TestResult {
        tokio::time::timeout(PATIENCE, async {
            while self.count(status).await? != expected {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok::<_, sqlx::Error>(())
        })
        .await??;
        Ok(())
    }

    async fn stop(self, worker: JoinHandle<Result<(), ProcessError>>) -> TestResult {
        self.cancellation.cancel();
        worker.await??;
        self.database.cleanup().await?;
        Ok(())
    }
}

fn page() -> ScriptedResponse {
    ScriptedResponse::chunks([bytes::Bytes::from_static(PAGE)]).with_header(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("text/html"),
    )
}

#[tokio::test]
async fn a_slow_page_does_not_hold_up_the_next_capture() -> TestResult {
    let gate = Arc::new(Notify::new());
    let fixture = Fixture::create(vec![page().stall_until(Arc::clone(&gate)), page()]).await?;
    fixture.queue(2).await?;
    let worker = fixture.start();

    fixture.wait_for("succeeded", 1).await?;
    assert_eq!(
        fixture.count("running").await?,
        1,
        "the slow page still waits"
    );

    gate.notify_one();
    fixture.wait_for("succeeded", 2).await?;
    fixture.stop(worker).await
}

/// A run in progress can have stored files that no row names yet, so nothing is erased meanwhile.
#[tokio::test]
async fn a_run_in_progress_holds_up_the_removal_of_a_document() -> TestResult {
    let gate = Arc::new(Notify::new());
    let fixture = Fixture::create(vec![page().stall_until(Arc::clone(&gate))]).await?;
    fixture.queue(1).await?;
    let worker = fixture.start();
    fixture.wait_for("running", 1).await?;

    // Without a file to erase there is nothing to wait for.
    assert_eq!(remove_unknown_document(&fixture.worker).await?, "removed");
    extractor_persistence::queue_file(&fixture.worker.pool, &"a".repeat(64)).await?;
    assert_eq!(remove_unknown_document(&fixture.worker).await?, "pending");

    gate.notify_one();
    fixture.wait_for("succeeded", 1).await?;
    assert_eq!(remove_unknown_document(&fixture.worker).await?, "removed");
    fixture.stop(worker).await
}

/// Asks for a document of a user who has nothing, so only the runs of others can hold it up.
async fn remove_unknown_document(worker: &Worker) -> Result<String, Box<dyn std::error::Error>> {
    let router = library_router(
        worker.pool.clone(),
        worker.store.clone(),
        worker.gate.clone(),
        worker.admission.clone(),
        Arc::new("secret".into()),
    );
    let body = serde_json::json!({"tenant": format!("user:{}", uuid::Uuid::now_v7()),
        "document_id": uuid::Uuid::now_v7(), "requested_at": "2020-01-01T00:00:00Z"});
    let request = http::Request::post(REMOVAL_ROUTE)
        .header("authorization", "Bearer secret")
        .body(axum::body::Body::from(body.to_string()))?;
    let answer = router.oneshot(request).await?.into_body();
    let answer = axum::body::to_bytes(answer, 1_024).await?;
    let answer: serde_json::Value = serde_json::from_slice(&answer)?;
    let state = answer.get("state").and_then(serde_json::Value::as_str);
    Ok(state.ok_or("no state")?.to_owned())
}

#[tokio::test]
async fn no_more_runs_start_than_the_limit_allows() -> TestResult {
    let gate = Arc::new(Notify::new());
    let stalled = || page().stall_until(Arc::clone(&gate));
    let mut fixture = Fixture::create(vec![stalled(), stalled(), page()]).await?;
    fixture.worker.config.worker.max_parallel_runs = 2;
    fixture.queue(3).await?;
    let worker = fixture.start();

    fixture.server.wait_for_requests(2).await;
    // Twenty polls of the worker: enough for a third claim if anything allowed one.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(fixture.count("running").await?, 2);
    assert_eq!(fixture.count("queued").await?, 1);

    gate.notify_waiters();
    fixture.wait_for("succeeded", 3).await?;
    fixture.stop(worker).await
}

#[tokio::test]
async fn a_run_longer_than_its_lease_is_not_started_again() -> TestResult {
    let gate = Arc::new(Notify::new());
    let mut fixture = Fixture::create(vec![page().stall_until(Arc::clone(&gate)), page()]).await?;
    fixture.worker.config.bus.worker_lease_seconds = 1;
    fixture.queue(1).await?;
    let worker = fixture.start();

    fixture.server.wait_for_requests(1).await;
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    assert_eq!(fixture.count("running").await?, 1);
    assert_eq!(
        fixture.server.request_count(),
        1,
        "a second worker slot must not take a run that is still in progress"
    );

    gate.notify_one();
    fixture.wait_for("succeeded", 1).await?;
    fixture.stop(worker).await
}

#[tokio::test]
async fn shutdown_lets_every_run_in_progress_finish() -> TestResult {
    let gate = Arc::new(Notify::new());
    let stalled = || page().stall_until(Arc::clone(&gate));
    let fixture = Fixture::create(vec![stalled(), stalled()]).await?;
    fixture.queue(2).await?;
    let worker = fixture.start();
    fixture.server.wait_for_requests(2).await;

    fixture.cancellation.cancel();
    fixture.queue(1).await?;
    gate.notify_waiters();
    tokio::time::timeout(PATIENCE, worker).await???;

    assert_eq!(fixture.count("succeeded").await?, 2);
    assert_eq!(fixture.count("queued").await?, 1, "nothing new starts");
    fixture.database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn a_page_is_not_parsed_before_its_memory_is_free() -> TestResult {
    let fixture = Fixture::create(vec![page()]).await?;
    fixture.queue(1).await?;
    let run = extractor_eventing::claim_queued_run(&fixture.worker.pool, "test", 60, 8_000_000)
        .await?
        .ok_or("the queued run did not lease")?;
    let budget = MemoryBudget::new(1_024 * 1_024);
    let other = budget.for_run();
    other.reserve(1_024 * 1_024).await;

    let Worker {
        pool,
        fetcher,
        store,
        peers,
        bus,
        config,
        ..
    } = &fixture.worker;
    let mut processed = std::pin::pin!(extractor_service::process_run(
        pool,
        fetcher,
        store,
        peers,
        &config.parser,
        &config.pdf,
        &config.providers,
        &config.render,
        &config.youtube,
        bus,
        &budget,
        &run,
    ));
    let early = tokio::time::timeout(Duration::from_secs(1), &mut processed).await;
    assert!(early.is_err(), "the page was parsed without memory for it");
    assert_eq!(
        fixture.server.request_count(),
        1,
        "the fetch needs no memory"
    );

    drop(other);
    tokio::time::timeout(PATIENCE, processed).await??;
    assert_eq!(fixture.count("succeeded").await?, 1);
    fixture.database.cleanup().await?;
    Ok(())
}

/// A worker that failed is started again in the same process, where its old parsers may still run.
#[tokio::test]
async fn a_restarted_worker_counts_the_parsers_of_its_former_runs() -> TestResult {
    let fixture = Fixture::create(vec![page()]).await?;
    fixture.queue(1).await?;
    let former = fixture.worker.memory.for_run();
    former.reserve(u64::MAX).await;

    let worker = fixture.start();
    fixture.wait_for("running", 1).await?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(fixture.count("running").await?, 1, "no memory is free");
    drop(former);
    fixture.wait_for("succeeded", 1).await?;
    fixture.stop(worker).await
}

/// Records a cancel of every run without touching the runs, as when a claim and a cancel overlap.
async fn request_cancels(pool: &sqlx::PgPool, runs: i64) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into extractor.operation_cancels (operation_id, owner_id, received_at)
         select operation_id, owner_id, now() from extractor.extraction_runs
          order by queued_at limit $1",
    )
    .bind(runs)
    .execute(pool)
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_cancel_stops_a_run_in_progress_and_frees_its_slot() -> TestResult {
    let gate = Arc::new(Notify::new());
    let mut fixture = Fixture::create(vec![page().stall_until(Arc::clone(&gate)), page()]).await?;
    fixture.worker.config.worker.max_parallel_runs = 1;
    fixture.queue(2).await?;
    let worker = fixture.start();
    fixture.server.wait_for_requests(1).await;

    request_cancels(&fixture.worker.pool, 1).await?;
    // The page of the first run never arrives, so only the cancel can end that run.
    fixture.wait_for("cancelled", 1).await?;
    fixture.wait_for("succeeded", 1).await?;
    let reported: i64 = sqlx::query_scalar(
        "select count(*) from extractor.outbox
          where payload #>> '{payload,status}' = 'cancelled'",
    )
    .fetch_one(&fixture.worker.pool)
    .await?;
    assert_eq!(reported, 1);
    fixture.stop(worker).await
}

#[tokio::test]
async fn a_run_cancelled_before_its_start_makes_no_request() -> TestResult {
    let fixture = Fixture::create(vec![page()]).await?;
    fixture.queue(1).await?;
    request_cancels(&fixture.worker.pool, 1).await?;
    let worker = fixture.start();

    fixture.wait_for("cancelled", 1).await?;
    assert_eq!(fixture.server.request_count(), 0);
    fixture.stop(worker).await
}

#[tokio::test]
async fn a_parser_keeps_its_memory_until_it_ends() -> TestResult {
    let budget = MemoryBudget::new(1_024);
    let cancelled = budget.for_run();
    cancelled.reserve(1_024).await;
    let (finish, finished) = std::sync::mpsc::channel::<()>();
    {
        // A parser thread cannot be stopped; dropping the run only stops the wait for it.
        let parsing = std::pin::pin!(cancelled.parse(move || finished.recv()));
        let waited = tokio::time::timeout(Duration::from_millis(50), parsing).await;
        assert!(waited.is_err());
    }
    drop(cancelled);

    let next = budget.for_run();
    assert!(!granted(&next, 1_024).await);
    finish.send(())?;
    tokio::time::timeout(PATIENCE, next.reserve(1_024)).await?;
    Ok(())
}

/// Whether a reservation is granted without waiting for anyone.
async fn granted(memory: &RunMemory, bytes: u64) -> bool {
    tokio::time::timeout(Duration::from_millis(50), memory.reserve(bytes))
        .await
        .is_ok()
}

#[tokio::test(start_paused = true)]
async fn runs_share_the_budget_and_return_what_they_held() {
    let budget = MemoryBudget::new(1_000 * 1_024);
    let (first, second) = (budget.for_run(), budget.for_run());

    assert!(granted(&first, 600 * 1_024).await);
    assert!(!granted(&second, 500 * 1_024).await);
    assert!(granted(&second, 400 * 1_024).await);

    first.release().await;
    drop(second);
    assert!(granted(&budget.for_run(), 1_000 * 1_024).await);
}

#[tokio::test(start_paused = true)]
async fn a_run_larger_than_the_budget_waits_until_it_is_alone() {
    let budget = MemoryBudget::new(1_024);
    let (small, large) = (budget.for_run(), budget.for_run());

    assert!(granted(&small, 1).await);
    assert!(!granted(&large, u64::MAX).await);
    small.release().await;
    assert!(granted(&large, u64::MAX).await);
    // The second reservation replaces the first, so a run never waits for itself.
    assert!(granted(&large, u64::MAX).await);
}

async fn queue_direct(pool: &sqlx::PgPool, url: &str) -> Result<(), sqlx::Error> {
    let command_id = uuid::Uuid::now_v7();
    let operation_id = uuid::Uuid::now_v7();
    let owner_id = uuid::Uuid::now_v7();
    let source_id = uuid::Uuid::now_v7();
    sqlx::query(
        "insert into extractor.sources
             (source_id, owner_id, original_url, normalized_url, canonical_url, host,
              classification, created_at)
         values ($1, $2, $3, $3, $3, 'localhost', 'generic_web', transaction_timestamp())",
    )
    .bind(source_id)
    .bind(owner_id)
    .bind(url)
    .execute(pool)
    .await?;
    sqlx::query(
        "insert into extractor.extraction_runs
             (run_id, command_id, operation_id, owner_id, correlation_id, source_id,
              status, policy_version, normalizer_version, parser_version, queued_at, producer)
         values ($1, $2, $3, $4, $5, $6, 'queued', 'ssrf-v1', 'url-v1', 'html-v1',
                 clock_timestamp(), 'ratatoskr-platform')",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(command_id)
    .bind(operation_id)
    .bind(owner_id)
    .bind(format!("operation:{operation_id}"))
    .bind(source_id)
    .execute(pool)
    .await?;
    Ok(())
}

#[expect(
    clippy::disallowed_methods,
    reason = "test-only broker location is not process configuration"
)]
fn nats_url() -> String {
    match std::env::var("EXTRACTOR_TEST_NATS_URL") {
        Ok(value) => value,
        Err(_) => "nats://127.0.0.1:4222".to_owned(),
    }
}
