//! A cancel is recorded, stops work of its own operation only, and is reported once.

use extractor_eventing::{
    Completion, ConsumeError, Reception, cancel_run, cancellation_requested, claim_queued_run,
    consume_cancel, consume_capture, fail_run,
};
use extractor_persistence::test_support::TestDatabase;
use extractor_test_support::capture::{CaptureCommandJson, cancel_command};
use ratatoskr_event_envelope::EventEnvelope;
use ratatoskr_operation_contracts::OperationReported;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const CAPTURE: &str = "cmd.content.capture.requested.v1";
const CANCEL: &str = "cmd.platform.operation.cancel_requested.v1";
const PLATFORM: &str = "ratatoskr-platform";

fn capture() -> CaptureCommandJson {
    CaptureCommandJson::url("https://example.test/article")
}

fn cancel_of(capture: &CaptureCommandJson) -> Vec<u8> {
    cancel_command(capture.operation_id, capture.tenant_user, PLATFORM)
}

async fn status(pool: &sqlx::PgPool) -> Result<String, sqlx::Error> {
    sqlx::query_scalar("select status from extractor.extraction_runs")
        .fetch_one(pool)
        .await
}

/// Statuses of all operation reports, in the order in which they were enqueued.
async fn reports(pool: &sqlx::PgPool) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let payloads: Vec<serde_json::Value> = sqlx::query_scalar(
        "select payload from extractor.outbox_events
          where subject = 'evt.platform.operation.reported.v1' order by enqueued_at, outbox_id",
    )
    .fetch_all(pool)
    .await?;
    let mut statuses = Vec::new();
    for payload in payloads {
        let report =
            serde_json::from_value::<EventEnvelope>(payload)?.payload_as::<OperationReported>()?;
        report.validate()?;
        statuses.push(serde_json::to_value(report.status)?.to_string());
    }
    Ok(statuses)
}

#[tokio::test]
async fn a_cancel_ends_a_queued_run_and_reports_it_once() -> TestResult {
    let database = TestDatabase::create().await?;
    let pool = database.database.pool();
    let capture = capture();
    consume_capture(pool, CAPTURE, &capture.to_bytes()).await?;

    let cancel = cancel_of(&capture);
    assert_eq!(
        consume_cancel(pool, CANCEL, &cancel).await?,
        Reception::Applied
    );
    assert_eq!(
        consume_cancel(pool, CANCEL, &cancel).await?,
        Reception::Duplicate
    );

    assert_eq!(status(pool).await?, "cancelled");
    assert_eq!(reports(pool).await?, ["\"queued\"", "\"cancelled\""]);
    assert!(
        claim_queued_run(pool, "test", 60, 8_000_000)
            .await?
            .is_none()
    );
    database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn a_cancel_can_arrive_before_its_capture() -> TestResult {
    let database = TestDatabase::create().await?;
    let pool = database.database.pool();
    let capture = capture();

    consume_cancel(pool, CANCEL, &cancel_of(&capture)).await?;
    assert_eq!(reports(pool).await?, [""; 0], "no run exists to report on");
    consume_capture(pool, CAPTURE, &capture.to_bytes()).await?;

    assert_eq!(status(pool).await?, "cancelled");
    assert_eq!(reports(pool).await?, ["\"cancelled\""]);
    database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn a_run_in_progress_is_cancelled_only_after_its_work_stopped() -> TestResult {
    let database = TestDatabase::create().await?;
    let pool = database.database.pool();
    let capture = capture();
    consume_capture(pool, CAPTURE, &capture.to_bytes()).await?;
    let run = claim_queued_run(pool, "test", 60, 8_000_000)
        .await?
        .ok_or("the run did not lease")?;
    assert!(!cancellation_requested(pool, run.run_id).await?);

    consume_cancel(pool, CANCEL, &cancel_of(&capture)).await?;
    assert_eq!(status(pool).await?, "running");
    assert_eq!(reports(pool).await?, ["\"queued\""]);
    assert!(cancellation_requested(pool, run.run_id).await?);

    assert_eq!(cancel_run(pool, run.run_id).await?, Completion::Applied);
    assert_eq!(cancel_run(pool, run.run_id).await?, Completion::Duplicate);
    assert_eq!(status(pool).await?, "cancelled");
    assert_eq!(reports(pool).await?, ["\"queued\"", "\"cancelled\""]);
    database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn a_late_cancel_leaves_the_reported_result() -> TestResult {
    let database = TestDatabase::create().await?;
    let pool = database.database.pool();
    let capture = capture();
    consume_capture(pool, CAPTURE, &capture.to_bytes()).await?;
    let run = claim_queued_run(pool, "test", 60, 8_000_000)
        .await?
        .ok_or("the run did not lease")?;
    fail_run(pool, run.run_id, "fetch", true, &[]).await?;

    consume_cancel(pool, CANCEL, &cancel_of(&capture)).await?;
    assert_eq!(cancel_run(pool, run.run_id).await?, Completion::Duplicate);
    assert_eq!(status(pool).await?, "failed");
    assert_eq!(reports(pool).await?, ["\"queued\"", "\"failed\""]);
    database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn a_cancel_of_another_owner_or_producer_has_no_effect() -> TestResult {
    let database = TestDatabase::create().await?;
    let pool = database.database.pool();
    let capture = capture();
    consume_capture(pool, CAPTURE, &capture.to_bytes()).await?;

    let stranger = cancel_command(capture.operation_id, uuid::Uuid::now_v7(), PLATFORM);
    consume_cancel(pool, CANCEL, &stranger).await?;
    let forged = cancel_command(capture.operation_id, capture.tenant_user, "ratatoskr-x");
    assert!(matches!(
        consume_cancel(pool, CANCEL, &forged).await,
        Err(ConsumeError::ForeignProducer)
    ));
    assert_eq!(status(pool).await?, "queued");

    // The cancel of the stranger does not hide the one of the owner.
    consume_cancel(pool, CANCEL, &cancel_of(&capture)).await?;
    assert_eq!(status(pool).await?, "cancelled");
    database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn old_cancels_are_removed() -> TestResult {
    let database = TestDatabase::create().await?;
    let pool = database.database.pool();
    for _ in 0..2 {
        consume_cancel(pool, CANCEL, &cancel_of(&capture())).await?;
        sqlx::query(
            "update extractor.operation_cancels set received_at = now() - interval '9 days'",
        )
        .execute(pool)
        .await?;
    }
    consume_cancel(pool, CANCEL, &cancel_of(&capture())).await?;
    let kept: i64 = sqlx::query_scalar("select count(*) from extractor.operation_cancels")
        .fetch_one(pool)
        .await?;
    assert_eq!(kept, 1);
    database.cleanup().await?;
    Ok(())
}
