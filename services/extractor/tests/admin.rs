//! Admin-plane lifecycle tests.

use std::net::{Ipv4Addr, SocketAddr};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use async_nats::jetstream::consumer::{AckPolicy, DeliverPolicy, pull};
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use extractor_eventing::BusConnection;
use extractor_persistence::test_support::TestDatabase;
use extractor_service::{RuntimeHealth, admin_router};
use extractor_test_support::TemporaryBlobRoot;
use extractor_test_support::broker::{AuthorizedBroker, TestIdentity};
use ratatoskr_service_runtime::Readiness;
use sqlx::ConnectOptions as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tower::ServiceExt as _;

const IDENTITY: &str = include_str!("../../../deploy/nats/identity.conf");
const REPORT_SUBJECT_ALLOW: &str = "\"evt.platform.operation.reported.v1\",";

#[tokio::test]
async fn readiness_follows_startup_and_drain() -> Result<(), Box<dyn std::error::Error>> {
    let readiness = Readiness::new();
    let outbox = readiness.component("outbox");
    let health = RuntimeHealth::new(readiness);
    let router = admin_router(health.clone(), async || "fetch_total 0\n".to_owned());

    assert_status(&router, "/health/live", StatusCode::OK).await?;
    assert_status(&router, "/health/ready", StatusCode::SERVICE_UNAVAILABLE).await?;

    health.mark_ready();
    assert_status(&router, "/health/ready", StatusCode::SERVICE_UNAVAILABLE).await?;
    outbox.ready();
    assert_status(&router, "/health/ready", StatusCode::OK).await?;
    outbox.down("publish_failed");
    let response = router
        .clone()
        .oneshot(Request::get("/health/ready").body(Body::empty())?)
        .await?;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = axum::body::to_bytes(response.into_body(), 1_024).await?;
    assert_eq!(&body[..], b"not ready\noutbox: publish_failed");
    outbox.ready();

    health.begin_drain();
    assert_status(&router, "/health/live", StatusCode::OK).await?;
    assert_status(&router, "/health/ready", StatusCode::SERVICE_UNAVAILABLE).await?;
    assert_status(&router, "/metrics", StatusCode::OK).await?;
    assert_status(&router, "/version", StatusCode::OK).await?;
    Ok(())
}

async fn assert_status(
    router: &Router,
    path: &str,
    expected: StatusCode,
) -> Result<(), Box<dyn std::error::Error>> {
    let response = router
        .clone()
        .oneshot(Request::get(path).body(Body::empty())?)
        .await?;
    assert_eq!(response.status(), expected);
    assert_eq!(
        response.headers().get(header::CACHE_CONTROL),
        Some(&HeaderValue::from_static("no-store"))
    );
    Ok(())
}

struct ProcessGuard(Child);

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A publisher the broker refuses must withdraw readiness, and an operator fixing the ACL must
/// restore it, without the relay ever stopping (XR-021 CONTRACTS.md R2-03).
#[tokio::test]
async fn readiness_follows_the_outbox_publisher() -> Result<(), Box<dyn std::error::Error>> {
    // The shipped EXTRACTOR stanza minus the operation-report subject: the broker accepts the
    // connection and the capture durable, and silently drops the publish.
    let identity = TestIdentity::generate()?;
    assert!(IDENTITY.contains(REPORT_SUBJECT_ALLOW));
    let broker = AuthorizedBroker::start(
        &identity.substitute_into(&IDENTITY.replace(REPORT_SUBJECT_ALLOW, ""))?,
    )
    .await?;
    let seed = identity.write_seed(broker.directory(), "extractor")?;
    provision_topology(&broker).await?;

    let database = TestDatabase::create().await?;
    let pool = database.database.pool();
    sqlx::query(
        "insert into extractor.outbox (message_id, subject, payload)
         values ($1, 'evt.platform.operation.reported.v1', '{\"probe\": true}'::jsonb)",
    )
    .bind(uuid::Uuid::now_v7())
    .execute(pool)
    .await?;

    let root = TemporaryBlobRoot::create().await?;
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let address = listener.local_addr()?;
    drop(listener);
    let database_url = pool.connect_options().to_url_lossy().to_string();
    let _process = ProcessGuard(
        Command::new(env!("CARGO_BIN_EXE_ratatoskr-extractor"))
            .env("RATATOSKR__BLOBS__ROOT", root.path())
            .env("RATATOSKR__DATABASE__URL", &database_url)
            .env("RATATOSKR__BUS__URL", broker.url())
            .env("RATATOSKR__BUS__NKEY_SEED_PATH", &seed)
            .env("RATATOSKR__BUS__POLL_INTERVAL_MS", "100")
            .env("RATATOSKR__ADMIN__BIND", address.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
    );
    wait_for_status(address, "/health/ready", 200, Duration::from_secs(10)).await?;

    // Three refused attempts of the queued row, each waiting out the acknowledgement deadline.
    wait_for_status(address, "/health/ready", 503, Duration::from_mins(1)).await?;
    let (_, body) = http_get(address, "/health/ready").await?;
    assert!(body.contains("outbox: publish_failed"), "{body}");
    let (_, metrics) = http_get(address, "/metrics").await?;
    assert!(
        metrics.contains("\nratatoskr_extractor_outbox_pending 1\n")
            && metrics.contains("\nratatoskr_extractor_outbox_undeliverable 0\n"),
        "{metrics}"
    );
    let published: bool =
        sqlx::query_scalar("select published_at is not null from extractor.outbox")
            .fetch_one(pool)
            .await?;
    assert!(!published);

    // The operator fixes the ACL; the relay, which never stopped, delivers on its next attempt.
    broker.reload_users(&identity.substitute_into(IDENTITY)?)?;
    wait_for_status(address, "/health/ready", 200, Duration::from_mins(1)).await?;
    let published: bool =
        sqlx::query_scalar("select published_at is not null from extractor.outbox")
            .fetch_one(pool)
            .await?;
    assert!(published);
    database.cleanup().await?;
    Ok(())
}

/// A bus that is not there yet, and a topology that Edge has not provisioned yet, make the process
/// wait and not exit: it is live, not ready, and becomes ready without a restart.
#[tokio::test]
async fn the_process_waits_for_the_bus_and_for_its_topology()
-> Result<(), Box<dyn std::error::Error>> {
    let database = TestDatabase::create().await?;
    let pool = database.database.pool();
    let root = TemporaryBlobRoot::create().await?;
    let start = |bus: &str, seed: Option<&std::path::Path>| -> std::io::Result<_> {
        let address = free_address()?;
        let mut command = Command::new(env!("CARGO_BIN_EXE_ratatoskr-extractor"));
        command
            .env("RATATOSKR__BLOBS__ROOT", root.path())
            .env(
                "RATATOSKR__DATABASE__URL",
                pool.connect_options().to_url_lossy().to_string(),
            )
            .env("RATATOSKR__BUS__URL", bus)
            .env("RATATOSKR__ADMIN__BIND", address.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(seed) = seed {
            command.env("RATATOSKR__BUS__NKEY_SEED_PATH", seed);
        }
        Ok((address, ProcessGuard(command.spawn()?)))
    };

    let nobody_listens = format!("nats://{}", free_address()?);
    let (address, mut process) = start(&nobody_listens, None)?;
    wait_for_status(address, "/health/live", 200, Duration::from_secs(10)).await?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(http_get(address, "/health/ready").await?.0, 503);
    assert!(process.0.try_wait()?.is_none(), "the process must not exit");
    let signal = Command::new("kill")
        .arg("-TERM")
        .arg(process.0.id().to_string())
        .status()?;
    assert!(signal.success());
    assert!(process.0.wait()?.success(), "the wait must end at a stop");

    let identity = TestIdentity::generate()?;
    let broker = AuthorizedBroker::start(&identity.substitute_into(IDENTITY)?).await?;
    let seed = identity.write_seed(broker.directory(), "extractor")?;
    let (address, _process) = start(broker.url(), Some(&seed))?;
    wait_for_status(address, "/health/live", 200, Duration::from_secs(10)).await?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(http_get(address, "/health/ready").await?.0, 503);
    provision_topology(&broker).await?;
    wait_for_status(address, "/health/ready", 200, Duration::from_secs(30)).await?;
    database.cleanup().await?;
    Ok(())
}

fn free_address() -> std::io::Result<SocketAddr> {
    std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()
}

/// Provisions the streams and the three fixed durables the way Edge does.
async fn provision_topology(broker: &AuthorizedBroker) -> Result<(), Box<dyn std::error::Error>> {
    let administrator = BusConnection::connect_with_options(
        broker.url(),
        async_nats::ConnectOptions::with_user_and_password(
            AuthorizedBroker::ADMIN_USER.to_owned(),
            broker.admin_password().to_owned(),
        ),
    )
    .await?;
    administrator.ensure_command_stream().await?;
    administrator.ensure_event_stream().await?;
    let context = administrator.context();
    context
        .create_consumer_on_stream(
            pull::Config {
                durable_name: Some("ratatoskr_extractor_capture".to_owned()),
                filter_subject: "cmd.content.capture.requested.v1".to_owned(),
                ack_policy: AckPolicy::Explicit,
                ack_wait: Duration::from_secs(30),
                max_deliver: 12,
                ..pull::Config::default()
            },
            "ratatoskr_commands",
        )
        .await?;
    context
        .create_consumer_on_stream(
            pull::Config {
                durable_name: Some("ratatoskr_extractor_operation_cancels".to_owned()),
                filter_subject: "cmd.platform.operation.cancel_requested.v1".to_owned(),
                ack_policy: AckPolicy::Explicit,
                ack_wait: Duration::from_secs(30),
                ..pull::Config::default()
            },
            "ratatoskr_commands",
        )
        .await?;
    context
        .create_consumer_on_stream(
            pull::Config {
                durable_name: Some("ratatoskr_extractor_render_awaits".to_owned()),
                filter_subject: "evt.content.render.>".to_owned(),
                ack_policy: AckPolicy::None,
                deliver_policy: DeliverPolicy::New,
                ack_wait: Duration::from_secs(30),
                ..pull::Config::default()
            },
            "ratatoskr_events",
        )
        .await?;
    Ok(())
}

async fn wait_for_status(
    address: SocketAddr,
    path: &str,
    expected: u16,
    within: Duration,
) -> Result<(), Box<dyn std::error::Error>> {
    let deadline = Instant::now() + within;
    loop {
        if let Ok((status, _)) = http_get(address, path).await
            && status == expected
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!("{path} never answered {expected}").into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn http_get(
    address: SocketAddr,
    path: &str,
) -> Result<(u16, String), Box<dyn std::error::Error>> {
    let mut stream = tokio::net::TcpStream::connect(address).await?;
    let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await?;
    let mut response = String::new();
    stream.read_to_string(&mut response).await?;
    let status = response
        .lines()
        .next()
        .and_then(|line| line.split_ascii_whitespace().nth(1))
        .ok_or("HTTP status is missing")?
        .parse()?;
    let body = response
        .split_once("\r\n\r\n")
        .map_or_default(|(_, body)| body.to_owned());
    Ok((status, body))
}
