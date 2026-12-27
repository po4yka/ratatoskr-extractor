#![forbid(unsafe_code)]

//! Ratatoskr Extractor process entry point.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use extractor_blob_store::BlobStore;
use extractor_core::{BusConfig, ExtractorConfig};
use extractor_eventing::{
    BusConnection, BusError, RenderBus, spawn_consumers, spawn_render_awaits_check,
};
use extractor_persistence::{Database, PersistenceError};
use extractor_safe_fetch::SafeFetcher;
use extractor_service::{
    AdmissionController, MemoryBudget, PeerBlobs, ProcessError, RuntimeHealth, SWEEP_INTERVAL,
    ShutdownCoordinator, StoreGate, Worker, admin_router, feed_reader_router, library_router,
    outbox_metrics, sweep_files,
};
use ratatoskr_service_runtime::{Readiness, Supervisor, connect_when_up};
use secrecy::ExposeSecret as _;
use tokio_util::sync::CancellationToken;

/// How much longer than a run the other background tasks may take to stop.
const DRAIN_MARGIN: Duration = Duration::from_secs(5);

#[tokio::main]
async fn main() {
    let config = match extractor_core::load() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("{}", error.report());
            std::process::exit(error.exit_code().into());
        }
    };
    match command() {
        Ok(Command::CheckConfig) => {}
        Ok(Command::Run) => {
            if let Err(error) = run(config).await {
                eprintln!("extractor startup or runtime failed: {error}");
                std::process::exit(1);
            }
        }
        Err(()) => {
            eprintln!("usage: ratatoskr-extractor [check-config]");
            std::process::exit(64);
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Command {
    Run,
    CheckConfig,
}

fn command() -> Result<Command, ()> {
    let mut arguments = std::env::args_os().skip(1);
    match (arguments.next(), arguments.next()) {
        (None, None) => Ok(Command::Run),
        (Some(value), None) if value == "check-config" => Ok(Command::CheckConfig),
        _ => Err(()),
    }
}

async fn run(config: ExtractorConfig) -> Result<(), ProcessError> {
    let telemetry = extractor_telemetry::init(&config.telemetry)?;
    let result = run_initialized(&config, &telemetry).await;
    telemetry.shutdown();
    result
}

async fn run_initialized(
    config: &ExtractorConfig,
    telemetry: &extractor_telemetry::TelemetryGuard,
) -> Result<(), ProcessError> {
    let store = BlobStore::new(Path::new(&config.blobs.root));
    store.prepare().await?;
    let peers = PeerBlobs::new(&config.blobs)?;
    let fetcher = SafeFetcher::new(config.fetch.clone(), &config.blobs.root)?;
    let database = Database::connect(
        config.database.url.expose_secret(),
        config.database.max_connections,
        Duration::from_millis(config.database.acquire_timeout_ms),
    )
    .await?;
    database.apply_schema().await?;
    let listener = tokio::net::TcpListener::bind(config.admin.bind).await?;
    // Bound before the start is reported, so that a taken port is a failed start.
    let feeds = match &config.api.feed_reader_service_secret {
        Some(secret) => Some((
            tokio::net::TcpListener::bind(config.api.bind).await?,
            secret.clone(),
        )),
        None => None,
    };
    let readiness = Readiness::new();
    let health = RuntimeHealth::new(readiness.clone());
    let admission = AdmissionController::new();
    let grace = Duration::from_secs(config.shutdown.grace_seconds);
    let shutdown = ShutdownCoordinator::new(health.clone(), admission.clone(), grace);
    let (metrics, pool) = (telemetry.metrics_handle(), database.pool().clone());
    let router = admin_router(health.clone(), move || {
        let (metrics, pool) = (metrics.clone(), pool.clone());
        async move { metrics.render() + &outbox_metrics(&pool).await }
    });
    let server_cancel = CancellationToken::new();
    let gate = StoreGate::default();
    let mut server = serve(listener, router, &server_cancel);
    let feeds = feeds.map(|(listener, secret)| {
        let secret = Arc::new(secret);
        let router = feed_reader_router(&fetcher, admission.clone(), Arc::clone(&secret)).merge(
            library_router(
                database.pool().clone(),
                store.clone(),
                gate.clone(),
                admission.clone(),
                secret,
            ),
        );
        serve(listener, router, &server_cancel)
    });
    let mut tasks = Supervisor::new(readiness.clone(), CancellationToken::new());
    spawn_sweep(&mut tasks, database.pool(), &store, &gate);
    let worker = |bus: RenderBus| Worker {
        pool: database.pool().clone(),
        fetcher,
        store,
        peers,
        bus,
        admission,
        memory: MemoryBudget::new(config.worker.memory_budget_bytes),
        gate,
        config: config.clone(),
    };

    // The branches that lose are dropped: the tasks that already run belong to `tasks`.
    let ended = tokio::select! {
        () = wait_for_signal() => Ok(()),
        result = &mut server => result.map_err(ProcessError::from).and_then(|end| Ok(end?)),
        result = work(&config.bus, database.pool(), worker, &mut tasks, &readiness, &health) => result,
    };
    // A run in progress ends within the grace period, so the longer limit is for the others.
    let ((), drained) = tokio::join!(shutdown.shutdown(), tasks.drain(grace + DRAIN_MARGIN));
    server_cancel.cancel();
    if !server.is_finished() {
        server.await??;
    }
    if let Some(feeds) = feeds {
        feeds.await??;
    }
    database.close().await;
    ended?;
    Ok(drained?)
}

/// Serves `router` until `stop`, and then until the open requests end.
fn serve(
    listener: tokio::net::TcpListener,
    router: axum::Router,
    stop: &CancellationToken,
) -> tokio::task::JoinHandle<std::io::Result<()>> {
    let stop = stop.child_token();
    tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(stop.cancelled_owned())
            .await
    })
}

/// Connects the bus, starts the background tasks and then waits for ever.
///
/// The process serves its operator listener while the bus is down or while Edge has not provisioned
/// the topology. It is not ready then, and it becomes ready without a restart.
async fn work(
    settings: &BusConfig,
    pool: &sqlx::PgPool,
    worker: impl FnOnce(RenderBus) -> Worker,
    tasks: &mut Supervisor,
    readiness: &Readiness,
    health: &RuntimeHealth,
) -> Result<(), ProcessError> {
    let connection = readiness.component("bus");
    // Only the signal ends the wait, and it drops this future.
    let never = CancellationToken::new();
    let connected = connect_when_up(&connection, &never, || Box::pin(connect(settings))).await;
    let Some(client) = connected else {
        return Ok(());
    };
    let bus = BusConnection::new(client);
    let relay = extractor_eventing::relay(
        pool,
        bus.client(),
        Duration::from_millis(settings.poll_interval_ms),
        settings.outbox_batch_size,
    );
    tasks.spawn_relay(relay.map_err(PersistenceError::Query)?);
    spawn_consumers(tasks, &bus, pool, &settings.durable_name).map_err(PersistenceError::Query)?;
    if !settings.provision_topology {
        spawn_render_awaits_check(tasks, &bus);
    }
    let worker = worker(RenderBus::new(
        bus.context().clone(),
        settings.provision_topology,
    ));
    tasks.spawn("worker", move |attempt| {
        let worker = worker.clone();
        async move {
            attempt.component.ready();
            Ok(worker.run(attempt.shutdown).await?)
        }
    });
    health.mark_ready();
    std::future::pending().await
}

/// Sweeps the store at the start and then every ten minutes. It needs no bus.
fn spawn_sweep(tasks: &mut Supervisor, pool: &sqlx::PgPool, store: &BlobStore, gate: &StoreGate) {
    let (pool, store, gate) = (pool.clone(), store.clone(), gate.clone());
    tasks.spawn("store_sweep", move |attempt| {
        let (pool, store, gate) = (pool.clone(), store.clone(), gate.clone());
        async move {
            attempt.component.ready();
            while !attempt.shutdown.is_cancelled() {
                sweep_files(&pool, &store, &gate).await?;
                let pause = tokio::time::sleep(SWEEP_INTERVAL);
                attempt.shutdown.run_until_cancelled(pause).await;
            }
            Ok(())
        }
    });
}

async fn connect(settings: &BusConfig) -> Result<async_nats::Client, BusError> {
    let bus = match &settings.nkey_seed_path {
        Some(path) => BusConnection::connect_with_nkey(&settings.url, path).await?,
        None => BusConnection::connect(&settings.url).await?,
    };
    if settings.provision_topology {
        bus.provision_topology(&settings.durable_name).await?;
    }
    Ok(bus.client().clone())
}

#[cfg(unix)]
async fn wait_for_signal() {
    let terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate());
    match terminate {
        Ok(mut terminate) => {
            tokio::select! {
                result = tokio::signal::ctrl_c() => { let _ = result; }
                signal = terminate.recv() => { let _ = signal; }
            }
        }
        Err(_) => {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}

#[cfg(not(unix))]
async fn wait_for_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
