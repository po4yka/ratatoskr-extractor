//! Transactional command inbox and queued work behavior.

use extractor_eventing::{CommandProcessor, Reception, consume_capture};
use extractor_persistence::test_support::TestDatabase;
use extractor_test_support::capture::CaptureCommandJson;
use ratatoskr_service_runtime::{Disposition, Incoming, Processor as _};

const SUBJECT: &str = "cmd.content.capture.requested.v1";

#[tokio::test]
async fn one_command_creates_one_queued_run_under_redelivery()
-> Result<(), Box<dyn std::error::Error>> {
    let database = TestDatabase::create().await?;
    let command = CaptureCommandJson::url("https://example.test/article?utm_source=noise")
        .with_idempotency("capture-queued-once")
        .to_bytes();

    assert_eq!(
        consume_capture(database.database.pool(), SUBJECT, &command).await?,
        Reception::Applied
    );
    assert_eq!(
        consume_capture(database.database.pool(), SUBJECT, &command).await?,
        Reception::Duplicate
    );

    for (table, sql, expected) in [
        (
            "extractor.inbox",
            "select count(*) from extractor.inbox",
            1_i64,
        ),
        (
            "extractor.sources",
            "select count(*) from extractor.sources",
            1_i64,
        ),
        (
            "extractor.extraction_runs",
            "select count(*) from extractor.extraction_runs",
            1_i64,
        ),
    ] {
        let count: i64 = sqlx::query_scalar(sql)
            .fetch_one(database.database.pool())
            .await?;
        assert_eq!(count, expected, "{table}");
    }
    let status: String = sqlx::query_scalar("select status from extractor.extraction_runs")
        .fetch_one(database.database.pool())
        .await?;
    assert_eq!(status, "queued");
    let has_owner: bool =
        sqlx::query_scalar("select owner_id is not null from extractor.extraction_runs")
            .fetch_one(database.database.pool())
            .await?;
    assert!(has_owner);

    database.cleanup().await?;
    Ok(())
}

/// The inbox forgets a command after 8 days. The run stays, and it still absorbs the command, also
/// when its operation has ended.
#[tokio::test]
async fn a_command_that_the_inbox_forgot_does_not_run_its_ended_operation_again()
-> Result<(), Box<dyn std::error::Error>> {
    let database = TestDatabase::create().await?;
    let pool = database.database.pool();
    let old = CaptureCommandJson::url("https://example.test/old");
    consume_capture(pool, SUBJECT, &old.to_bytes()).await?;
    for statement in [
        "update extractor.inbox set consumed_at = now() - interval '9 days'",
        "update extractor.extraction_runs
            set status = 'succeeded', started_at = queued_at, completed_at = queued_at",
    ] {
        sqlx::query(statement).execute(pool).await?;
    }

    let captures = CommandProcessor::captures(pool)?;
    let new = CaptureCommandJson::url("https://example.test/new");
    let disposition = captures
        .process(&Incoming::new(SUBJECT, new.to_bytes()))
        .await;
    assert_eq!(disposition, Disposition::Done);
    let kept: Vec<uuid::Uuid> = sqlx::query_scalar("select message_id from extractor.inbox")
        .fetch_all(pool)
        .await?;
    assert_eq!(kept, [new.command_id]);

    assert_eq!(
        consume_capture(pool, SUBJECT, &old.to_bytes()).await?,
        Reception::Duplicate
    );
    let counts: (i64, i64) = sqlx::query_as(
        "select (select count(*) from extractor.extraction_runs),
                (select count(*) from extractor.outbox)",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(counts, (2, 2), "the repeated command has no second effect");
    let waiting: Vec<uuid::Uuid> = sqlx::query_scalar(
        "select command_id from extractor.extraction_runs where status = 'queued'",
    )
    .fetch_all(pool)
    .await?;
    assert_eq!(waiting, [new.command_id]);
    database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn an_invalid_command_is_refused_and_a_database_failure_is_retried()
-> Result<(), Box<dyn std::error::Error>> {
    let database = TestDatabase::create().await?;
    let pool = database.database.pool();
    let captures = CommandProcessor::captures(pool)?;
    let invalid = Incoming::new(SUBJECT, b"{}".as_slice());
    assert!(matches!(
        captures.process(&invalid).await,
        Disposition::Reject(_)
    ));

    let command = CaptureCommandJson::url("https://example.test/article");
    let valid = Incoming::new(SUBJECT, command.to_bytes());
    sqlx::query("alter table extractor.sources rename to unavailable")
        .execute(pool)
        .await?;
    assert_eq!(captures.process(&valid).await, Disposition::Retry);
    sqlx::query("alter table extractor.unavailable rename to sources")
        .execute(pool)
        .await?;
    // The failed attempt left no inbox row behind, so the next delivery applies the command.
    assert_eq!(captures.process(&valid).await, Disposition::Done);
    let runs: i64 = sqlx::query_scalar("select count(*) from extractor.extraction_runs")
        .fetch_one(pool)
        .await?;
    assert_eq!(runs, 1);
    database.cleanup().await?;
    Ok(())
}
