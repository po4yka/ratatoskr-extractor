//! A page that is not UTF-8 reaches the published document as readable text, on every route that
//! turns a fetched page into Document IR.

use async_nats::jetstream;
use extractor_blob_store::BlobStore;
use extractor_core::ExtractorConfig;
use extractor_eventing::{RenderBus, claim_queued_run};
use extractor_persistence::test_support::TestDatabase;
use extractor_safe_fetch::SafeFetcher;
use extractor_test_support::{
    MAX_EVENT_BYTES, ScriptedResponse, ScriptedServer, TemporaryBlobRoot, windows_1251,
};

const SENTENCE: &str = "Ворон каждое утро облетает город и вечером пересказывает хозяину все, что видел и слышал на площади.";

/// The page itself does not say how it is encoded; only the header does.
fn page() -> ScriptedResponse {
    let html = format!(
        "<!doctype html><html><head><title>Ворон</title></head><body><article><h1>Ворон</h1>\
         <p>{SENTENCE}</p><p>{SENTENCE}</p></article></body></html>"
    );
    ScriptedResponse::chunks([bytes::Bytes::from(windows_1251(&html))]).with_header(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("text/html; charset=Windows-1251"),
    )
}

#[tokio::test]
async fn an_ordinary_page_is_read_in_the_encoding_of_its_header()
-> Result<(), Box<dyn std::error::Error>> {
    assert_readable("generic_web").await
}

#[tokio::test]
async fn the_html_fallback_is_read_in_the_encoding_of_its_header()
-> Result<(), Box<dyn std::error::Error>> {
    // A YouTube address without a video id takes the generic HTML attempt.
    assert_readable("youtube").await
}

async fn assert_readable(classification: &str) -> Result<(), Box<dyn std::error::Error>> {
    let server = ScriptedServer::start(vec![page()]).await?;
    let database = TestDatabase::create().await?;
    let pool = database.database.pool();
    let root = TemporaryBlobRoot::create().await?;
    let store = BlobStore::new(root.path());
    let mut config = ExtractorConfig::built_in(root.path());
    config.fetch.allowed_ports = vec![server.port()];
    let fetcher = SafeFetcher::new_for_test(config.fetch.clone(), store.clone())?;
    let bus = RenderBus::new(
        jetstream::new(async_nats::connect(&nats_url()).await?),
        true,
    );
    let address = server.uri("/page").replace("127.0.0.1", "localhost");
    queue_direct(pool, &address, classification).await?;
    let run = claim_queued_run(pool, "test-worker", 60, MAX_EVENT_BYTES)
        .await?
        .ok_or("the queued run did not lease")?;

    Box::pin(extractor_service::process_run(
        pool,
        &fetcher,
        &store,
        &store,
        &config.parser,
        &config.pdf,
        &config.providers,
        &config.render,
        &config.youtube,
        &bus,
        &extractor_service::MemoryBudget::unlimited(),
        &run,
    ))
    .await?;

    let event: String = sqlx::query_scalar(
        "select payload::text from extractor.outbox_events
          where subject = 'evt.content.document.extracted.v1'",
    )
    .fetch_one(pool)
    .await?;
    assert!(event.contains(SENTENCE), "{event}");
    let recorded: Vec<Option<String>> =
        sqlx::query_scalar("select declared_charset from extractor.fetches where run_id = $1")
            .bind(run.run_id)
            .fetch_all(pool)
            .await?;
    assert_eq!(
        recorded,
        [Some("windows-1251".to_owned())],
        "reprocessing the stored bytes needs the encoding that only the header named"
    );
    database.cleanup().await?;
    Ok(())
}

async fn queue_direct(
    pool: &sqlx::PgPool,
    url: &str,
    classification: &str,
) -> Result<(), sqlx::Error> {
    let command_id = uuid::Uuid::now_v7();
    let operation_id = uuid::Uuid::now_v7();
    let owner_id = uuid::Uuid::now_v7();
    let source_id = uuid::Uuid::now_v7();
    sqlx::query(
        "insert into extractor.inbox_events (command_id, subject, command_type, producer, received_at)
         values ($1, 'cmd.content.capture.requested.v1', 'content.capture.requested.v1',
                 'ratatoskr-platform', transaction_timestamp())",
    )
    .bind(command_id)
    .execute(pool)
    .await?;
    sqlx::query(
        "insert into extractor.sources
             (source_id, owner_id, original_url, normalized_url, canonical_url, host,
              classification, created_at)
         values ($1, $2, $3, $3, $3, 'localhost', $4, transaction_timestamp())",
    )
    .bind(source_id)
    .bind(owner_id)
    .bind(url)
    .bind(classification)
    .execute(pool)
    .await?;
    sqlx::query(
        "insert into extractor.extraction_runs
             (run_id, command_id, operation_id, owner_id, correlation_id, source_id,
              status, policy_version, normalizer_version, parser_version, queued_at)
         values ($1, $2, $3, $4, $5, $6, 'queued', 'ssrf-v1', 'url-v1', 'html-v1',
                 transaction_timestamp())",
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
