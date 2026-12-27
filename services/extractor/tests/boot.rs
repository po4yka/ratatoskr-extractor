//! Real process smoke test.

use std::net::{Ipv4Addr, SocketAddr};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use extractor_eventing::BusConnection;
use extractor_persistence::test_support::TestDatabase;
use extractor_service::{FEED_READ_ROUTE, REMOVAL_ROUTE, REMOVED_ADDRESS_ROUTE};
use extractor_test_support::TemporaryBlobRoot;
use sqlx::ConnectOptions as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const SECRET: &str = "0123456789abcdef0123456789abcdef";

struct ProcessGuard(Child);

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn configured_process_serves_each_route_on_its_listener()
-> Result<(), Box<dyn std::error::Error>> {
    let database = TestDatabase::create().await?;
    let root = TemporaryBlobRoot::create().await?;
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let address = listener.local_addr()?;
    let api_listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let api = api_listener.local_addr()?;
    drop((listener, api_listener));
    let binary = env!("CARGO_BIN_EXE_ratatoskr-extractor");
    let database_url = database
        .database
        .pool()
        .connect_options()
        .to_url_lossy()
        .to_string();
    let bus_url = bus_url();
    let durable = format!("extractor_boot_{}", uuid::Uuid::now_v7().simple());
    let stream = prepare_durable(&bus_url, &durable).await?;

    let check = Command::new(binary)
        .arg("check-config")
        .env("RATATOSKR__BLOBS__ROOT", root.path())
        .env("RATATOSKR__DATABASE__URL", &database_url)
        .env("RATATOSKR__BUS__URL", &bus_url)
        .env("RATATOSKR__BUS__DURABLE_NAME", &durable)
        .env("RATATOSKR__BUS__PROVISION_TOPOLOGY", "true")
        .env("RATATOSKR__ADMIN__BIND", address.to_string())
        .output()?;
    assert!(check.status.success());
    assert!(std::net::TcpStream::connect(address).is_err());

    let child = Command::new(binary)
        .env("RATATOSKR__BLOBS__ROOT", root.path())
        .env("RATATOSKR__DATABASE__URL", &database_url)
        .env("RATATOSKR__BUS__URL", &bus_url)
        .env("RATATOSKR__BUS__DURABLE_NAME", &durable)
        .env("RATATOSKR__BUS__PROVISION_TOPOLOGY", "true")
        .env("RATATOSKR__ADMIN__BIND", address.to_string())
        .env("RATATOSKR__API__BIND", api.to_string())
        .env("RATATOSKR__API__FEED_READER_SERVICE_SECRET", SECRET)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut process = ProcessGuard(child);
    wait_for_status(address, "/health/ready", 200).await?;

    for path in ["/health/live", "/health/ready", "/metrics", "/version"] {
        assert_eq!(http_status(address, path).await?, 200);
    }
    assert_eq!(http_status(address, "/fetch").await?, 404);
    // The routes take only POST, and the listener has nothing else.
    for route in [FEED_READ_ROUTE, REMOVAL_ROUTE, REMOVED_ADDRESS_ROUTE] {
        assert_eq!(http_status(address, route).await?, 404);
        assert_eq!(http_status(api, route).await?, 405);
    }
    assert_eq!(http_status(api, "/metrics").await?, 404);

    // Two probes leave no trace. A wrong secret and a wrong request do, one each.
    for (secret, body, status) in [
        (SECRET, "", 400),
        (SECRET, "", 400),
        ("wrong", "", 401),
        (SECRET, "{}", 400),
    ] {
        assert_eq!(post_feed_read(api, secret, body).await?, status, "{body:?}");
    }
    let (_, metrics) = http(address, "GET /metrics HTTP/1.1", "").await?;
    let mut counted = metrics
        .lines()
        .filter(|line| line.starts_with("ratatoskr_extractor_feed_reads_total{"))
        .collect::<Vec<_>>();
    counted.sort_unstable();
    assert_eq!(counted.len(), 2, "{counted:?}");
    assert!(counted[0].contains("\"invalid_request\"") && counted[0].ends_with(" 1"));
    assert!(counted[1].contains("\"unauthorized\"") && counted[1].ends_with(" 1"));

    let signal = Command::new("kill")
        .arg("-TERM")
        .arg(process.0.id().to_string())
        .status()?;
    assert!(signal.success());
    wait_for_exit(&mut process.0).await?;
    let mut output = process.0.stdout.take().ok_or("no output")?;
    let log = std::io::read_to_string(&mut output)?;
    let reads = log.lines().filter(|line| line.contains("feed_read\""));
    assert_eq!(reads.count(), 2, "{log}");
    stream.delete_consumer(&durable).await?;
    database.cleanup().await?;
    Ok(())
}

async fn prepare_durable(
    bus_url: &str,
    durable: &str,
) -> Result<async_nats::jetstream::stream::Stream, Box<dyn std::error::Error>> {
    let publisher = BusConnection::connect(bus_url).await?;
    publisher.ensure_command_stream().await?;
    let stream = publisher.context().get_stream("ratatoskr_commands").await?;
    stream
        .get_or_create_consumer(
            durable,
            async_nats::jetstream::consumer::pull::Config {
                durable_name: Some(durable.to_owned()),
                filter_subject: "cmd.content.capture.requested.v1".to_owned(),
                deliver_policy: async_nats::jetstream::consumer::DeliverPolicy::New,
                ack_policy: async_nats::jetstream::consumer::AckPolicy::Explicit,
                ack_wait: Duration::from_secs(30),
                max_deliver: 12,
                ..async_nats::jetstream::consumer::pull::Config::default()
            },
        )
        .await?;
    Ok(stream)
}

#[expect(
    clippy::disallowed_methods,
    reason = "test-only broker location is not process configuration"
)]
fn bus_url() -> String {
    match std::env::var("EXTRACTOR_TEST_NATS_URL") {
        Ok(value) => value,
        Err(_) => "nats://127.0.0.1:4222".to_owned(),
    }
}

async fn wait_for_status(
    address: SocketAddr,
    path: &str,
    expected: u16,
) -> Result<(), Box<dyn std::error::Error>> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(status) = http_status(address, path).await
            && status == expected
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("admin listener did not become ready".into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn http_status(address: SocketAddr, path: &str) -> Result<u16, Box<dyn std::error::Error>> {
    Ok(http(address, &format!("GET {path} HTTP/1.1"), "").await?.0)
}

async fn post_feed_read(
    address: SocketAddr,
    secret: &str,
    body: &str,
) -> Result<u16, Box<dyn std::error::Error>> {
    let head = format!(
        "POST {FEED_READ_ROUTE} HTTP/1.1\r\nAuthorization: Bearer {secret}\r\nContent-Length: {}",
        body.len()
    );
    Ok(http(address, &head, body).await?.0)
}

/// Sends one request and returns the status and the whole response.
async fn http(
    address: SocketAddr,
    head: &str,
    body: &str,
) -> Result<(u16, String), Box<dyn std::error::Error>> {
    let mut stream = tokio::net::TcpStream::connect(address).await?;
    let request = format!("{head}\r\nHost: localhost\r\nConnection: close\r\n\r\n{body}");
    stream.write_all(request.as_bytes()).await?;
    let mut response = String::new();
    stream.read_to_string(&mut response).await?;
    let line = response
        .lines()
        .next()
        .ok_or("HTTP status line is missing")?;
    let status = line
        .split_ascii_whitespace()
        .nth(1)
        .ok_or("HTTP status code is missing")?
        .parse()?;
    Ok((status, response))
}

async fn wait_for_exit(child: &mut Child) -> Result<(), Box<dyn std::error::Error>> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait()? {
            if status.success() {
                return Ok(());
            }
            return Err("extractor exited unsuccessfully".into());
        }
        if Instant::now() >= deadline {
            return Err("extractor did not stop after SIGTERM".into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
