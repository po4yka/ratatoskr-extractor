//! How this service uses the relay of `ratatoskr-service-runtime`. The crate tests the lease, the
//! delays, the size limit and the readiness themselves.

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use extractor_eventing::{BusConnection, consume_capture, outbox_stats, relay, relay_with};
use extractor_persistence::test_support::TestDatabase;
use extractor_test_support::capture::CaptureCommandJson;
use ratatoskr_service_runtime::{
    PassReport, PublishError, Publisher, Readiness, Relay, Supervisor,
};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

const POLL: Duration = Duration::from_millis(20);

/// Refuses every message.
struct Refusing;

impl Publisher for Refusing {
    fn publish(
        &self,
        _subject: &str,
        _message_id: &str,
        _payload: Vec<u8>,
    ) -> impl Future<Output = Result<u64, PublishError>> + Send {
        let refusal = std::io::Error::other("injected refusal");
        std::future::ready(Err(PublishError::Unacknowledged(refusal.into())))
    }
}

/// Finds its first message too large and accepts every later one.
struct OversizeFirst(AtomicUsize);

impl Publisher for OversizeFirst {
    fn publish(
        &self,
        _subject: &str,
        _message_id: &str,
        _payload: Vec<u8>,
    ) -> impl Future<Output = Result<u64, PublishError>> + Send {
        // Ordering: the counter orders nothing else; one task publishes.
        let call = self.0.fetch_add(1, Ordering::Relaxed);
        std::future::ready(if call == 0 {
            Err(PublishError::TooLarge)
        } else {
            Ok(1)
        })
    }
}

/// Queues one operation report for each of `count` captures.
async fn queue_reports(pool: &PgPool, count: usize) -> Result<(), Box<dyn std::error::Error>> {
    for index in 0..count {
        let command = CaptureCommandJson::url(&format!("https://example.test/article-{index}"));
        let subject = "cmd.content.capture.requested.v1";
        consume_capture(pool, subject, &command.to_bytes()).await?;
    }
    Ok(())
}

/// Makes every waiting message due now, then runs one pass.
async fn due_pass<P: Publisher>(
    pool: &PgPool,
    relay: &Relay<P>,
) -> Result<PassReport, sqlx::Error> {
    sqlx::query(
        "update extractor.outbox set next_attempt_at = clock_timestamp()
          where published_at is null and undeliverable_at is null",
    )
    .execute(pool)
    .await?;
    relay.pass(&CancellationToken::new()).await
}

#[tokio::test]
async fn an_outage_of_any_length_ends_with_the_message_published()
-> Result<(), Box<dyn std::error::Error>> {
    let database = TestDatabase::create().await?;
    let pool = database.database.pool();
    queue_reports(pool, 1).await?;

    let refusing = relay_with(pool, Refusing, POLL, 10)?;
    for pass in 1..=30 {
        let report = due_pass(pool, &refusing).await?;
        assert_eq!((report.failed, report.undeliverable), (1, 0), "pass {pass}");
    }

    let bus = BusConnection::connect(&nats_url()).await?;
    bus.ensure_event_stream().await?;
    let report = due_pass(pool, &relay(pool, bus.client(), POLL, 10)?).await?;
    assert_eq!(report.published, 1);

    // The bus holds the stored envelope under the identity of the event.
    let (message_id, payload, sequence): (uuid::Uuid, serde_json::Value, i64) =
        sqlx::query_as("select message_id, payload, stream_sequence from extractor.outbox")
            .fetch_one(pool)
            .await?;
    let stream = bus.context().get_stream("ratatoskr_events").await?;
    let message = stream.get_raw_message(u64::try_from(sequence)?).await?;
    assert_eq!(
        message.subject.as_str(),
        "evt.platform.operation.reported.v1"
    );
    assert_eq!(
        message.headers.get("Nats-Msg-Id").map(ToString::to_string),
        Some(message_id.to_string())
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&message.payload)?,
        payload
    );
    assert_eq!(
        payload.get("event_id").and_then(serde_json::Value::as_str),
        Some(message_id.to_string().as_str())
    );
    database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn an_oversize_message_is_counted_and_holds_nothing_up()
-> Result<(), Box<dyn std::error::Error>> {
    let database = TestDatabase::create().await?;
    let pool = database.database.pool();
    queue_reports(pool, 3).await?;
    let stats = outbox_stats(pool).await?;
    assert_eq!((stats.pending, stats.undeliverable), (3, 0));

    let publisher = OversizeFirst(AtomicUsize::new(0));
    let report = due_pass(pool, &relay_with(pool, publisher, POLL, 10)?).await?;
    assert_eq!((report.published, report.undeliverable), (2, 1));
    let stats = outbox_stats(pool).await?;
    assert_eq!((stats.pending, stats.undeliverable), (0, 1));
    database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn a_published_message_is_deleted_after_a_day() -> Result<(), Box<dyn std::error::Error>> {
    let database = TestDatabase::create().await?;
    let pool = database.database.pool();
    queue_reports(pool, 4).await?;
    for (position, change) in [
        (1, "published_at = now() - interval '25 hours'"),
        (2, "published_at = now() - interval '23 hours'"),
        (3, "undeliverable_at = now() - interval '25 hours'"),
        (4, "next_attempt_at = now() + interval '1 hour'"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "update extractor.outbox set {change} where position = $1"
        )))
        .bind(position)
        .execute(pool)
        .await?;
    }

    let mut tasks = Supervisor::new(Readiness::new(), CancellationToken::new());
    tasks.spawn_relay(relay_with(pool, Refusing, POLL, 10)?);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let kept = loop {
        let kept: Vec<i64> =
            sqlx::query_scalar("select position from extractor.outbox order by position")
                .fetch_all(pool)
                .await?;
        if kept.len() < 4 || std::time::Instant::now() > deadline {
            break kept;
        }
        tokio::time::sleep(POLL).await;
    };
    tasks.drain(Duration::from_secs(5)).await?;
    assert_eq!(kept, [2, 3, 4]);
    database.cleanup().await?;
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
