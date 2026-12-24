//! PDF blobs of the Telegram service and of Platform through the extractor pipeline (XR-021 CONTRACTS.md S11).

use async_nats::jetstream;
use extractor_blob_store::BlobStore;
use extractor_core::ExtractorConfig;
use extractor_eventing::{QueuedRun, RenderBus, claim_queued_run, consume_capture};
use extractor_persistence::test_support::TestDatabase;
use extractor_safe_fetch::SafeFetcher;
use extractor_test_support::MAX_EVENT_BYTES;
use extractor_test_support::TemporaryBlobRoot;
use extractor_test_support::capture::CaptureCommandJson;
use futures_util::stream;
use ratatoskr_document_contracts::ContentDocumentExtracted;
use ratatoskr_event_envelope::EventEnvelope;
use ratatoskr_identifiers::BlobRef;

const SUBJECT: &str = "cmd.content.capture.requested.v1";
const TEXT_PDF: &[u8] = include_bytes!("../../../crates/pdf/tests/fixtures/text-two-pages.pdf");
const NO_TEXT_PDF: &[u8] = include_bytes!("../../../crates/pdf/tests/fixtures/no-text-layer.pdf");

/// One database, an extractor store, and the blob roots of both peer services, all temporary.
struct Fixture {
    database: TestDatabase,
    extractor_root: TemporaryBlobRoot,
    telegram_root: TemporaryBlobRoot,
    platform_root: TemporaryBlobRoot,
}

impl Fixture {
    async fn create() -> Result<Self, Box<dyn std::error::Error>> {
        Ok(Self {
            database: TestDatabase::create().await?,
            extractor_root: TemporaryBlobRoot::create().await?,
            telegram_root: TemporaryBlobRoot::create().await?,
            platform_root: TemporaryBlobRoot::create().await?,
        })
    }

    fn extractor_store(&self) -> BlobStore {
        BlobStore::new(self.extractor_root.path())
    }

    fn telegram_store(&self) -> Result<BlobStore, Box<dyn std::error::Error>> {
        Ok(BlobStore::new(self.telegram_root.path()).with_owner("ratatoskr-telegram")?)
    }

    /// Stores `bytes` the way Platform does and returns the reference it would send.
    async fn platform_blob(
        &self,
        bytes: &'static [u8],
    ) -> Result<BlobRef, Box<dyn std::error::Error>> {
        let bytes = stream::iter([Ok::<_, std::io::Error>(bytes::Bytes::from_static(bytes))]);
        Ok(BlobStore::new(self.platform_root.path())
            .with_owner("ratatoskr-platform")?
            .store("application/pdf", bytes)
            .await?)
    }

    /// Stores `bytes` the way the Telegram service does and returns the reference it would send.
    async fn telegram_blob(
        &self,
        media_type: &str,
        bytes: &'static [u8],
    ) -> Result<BlobRef, Box<dyn std::error::Error>> {
        Ok(self
            .telegram_store()?
            .store(
                media_type,
                stream::iter([Ok::<_, std::io::Error>(bytes::Bytes::from_static(bytes))]),
            )
            .await?)
    }

    /// Queues and leases one blob run for `blob`, requested by a fresh owner.
    async fn lease(&self, blob: &BlobRef) -> Result<QueuedRun, Box<dyn std::error::Error>> {
        self.queue(uuid::Uuid::now_v7(), blob).await?;
        self.claim().await
    }

    /// Queues one capture command for `blob` on behalf of `owner`, without leasing it.
    async fn queue(
        &self,
        owner: uuid::Uuid,
        blob: &BlobRef,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut command = CaptureCommandJson::blob(
            blob.owner_service.as_str(),
            blob.digest.hex.as_str(),
            blob.media_type.as_str(),
            blob.length_bytes,
        )
        .with_idempotency(&format!("recapture-{}", uuid::Uuid::now_v7()));
        command.tenant_user = owner;
        consume_capture(self.database.database.pool(), SUBJECT, &command.to_bytes()).await?;
        Ok(())
    }

    /// Leases the oldest queued run.
    async fn claim(&self) -> Result<QueuedRun, Box<dyn std::error::Error>> {
        Ok(claim_queued_run(
            self.database.database.pool(),
            "test-worker",
            60,
            MAX_EVENT_BYTES,
        )
        .await?
        .ok_or("the blob command did not produce queued work")?)
    }

    async fn process(&self, run: &QueuedRun) -> Result<(), Box<dyn std::error::Error>> {
        let config = ExtractorConfig::built_in(self.extractor_root.path());
        Box::pin(self.process_with(run, config)).await
    }

    async fn process_with(
        &self,
        run: &QueuedRun,
        mut config: ExtractorConfig,
    ) -> Result<(), Box<dyn std::error::Error>> {
        config.blobs.telegram_root = self.telegram_root.path().to_path_buf();
        config.blobs.platform_root = self.platform_root.path().to_path_buf();
        let store = self.extractor_store();
        let fetcher = SafeFetcher::new_for_test(config.fetch.clone(), store.clone())?;
        let bus = RenderBus::new(
            jetstream::new(async_nats::connect(&nats_url()).await?),
            true,
        );
        Box::pin(extractor_service::process_run(
            self.database.database.pool(),
            &fetcher,
            &store,
            &extractor_service::PeerBlobs::new(&config.blobs)?,
            &config.parser,
            &config.pdf,
            &config.providers,
            &config.render,
            &config.youtube,
            &bus,
            &extractor_service::MemoryBudget::unlimited(),
            run,
        ))
        .await?;
        Ok(())
    }

    async fn outcome(
        &self,
        run: &QueuedRun,
    ) -> Result<(String, Option<String>), Box<dyn std::error::Error>> {
        Ok(sqlx::query_as(
            "select status, last_error_class from extractor.extraction_runs where run_id = $1",
        )
        .bind(run.run_id)
        .fetch_one(self.database.database.pool())
        .await?)
    }
}

#[tokio::test]
async fn blob_pdf_run_completes_end_to_end() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::create().await?;
    let pool = fixture.database.database.pool();
    let peer = fixture.telegram_blob("application/pdf", TEXT_PDF).await?;
    let run = fixture.lease(&peer).await?;

    Box::pin(fixture.process(&run)).await?;

    assert_eq!(fixture.outcome(&run).await?, ("succeeded".to_owned(), None));
    let urn = format!("urn:ratatoskr:blob:sha256:{}", peer.digest.hex.as_str());
    let payload: serde_json::Value = sqlx::query_scalar(
        "select payload from extractor.outbox
          where subject = 'evt.content.document.extracted.v1'",
    )
    .fetch_one(pool)
    .await?;
    let fact = serde_json::from_value::<EventEnvelope>(payload)?
        .payload_as::<ContentDocumentExtracted>()?;
    fact.validate()?;
    assert_eq!(fact.document.source_address.as_str(), urn);
    let provenance = fact
        .document
        .provenance
        .first()
        .ok_or("the document must carry provenance")?;
    assert_eq!(
        provenance.source_blob.owner_service.as_str(),
        "ratatoskr-extractor"
    );
    assert_eq!(provenance.source_blob.digest, peer.digest);
    assert_eq!(
        provenance.source_blob.media_type.as_str(),
        "application/pdf"
    );

    let artifacts: Vec<(String, String)> = sqlx::query_as(
        "select kind, digest_hex from extractor.artifacts where run_id = $1 order by kind",
    )
    .bind(run.run_id)
    .fetch_all(pool)
    .await?;
    assert_eq!(
        artifacts,
        vec![
            (
                "document_ir".to_owned(),
                fact.document_blob.digest.hex.as_str().to_owned()
            ),
            ("raw_source".to_owned(), peer.digest.hex.as_str().to_owned()),
        ]
    );
    let fetches: i64 =
        sqlx::query_scalar("select count(*) from extractor.fetches where run_id = $1")
            .bind(run.run_id)
            .fetch_one(pool)
            .await?;
    assert_eq!(fetches, 0, "a blob run performs no network fetch");
    let reports: i64 = sqlx::query_scalar(
        "select count(*) from extractor.outbox
          where subject = 'evt.platform.operation.reported.v1'
            and payload->'payload'->>'stage' = 'analysis'",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(reports, 1);

    fixture
        .extractor_store()
        .verify(&provenance.source_blob)
        .await?;
    fixture.database.cleanup().await?;
    Ok(())
}

/// Only Platform has the file, so the run passes only when the owner selects the root.
#[tokio::test]
async fn a_blob_of_platform_is_read_from_the_platform_root()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::create().await?;
    let peer = fixture.platform_blob(TEXT_PDF).await?;
    let run = fixture.lease(&peer).await?;
    let elsewhere = fixture
        .lease(&BlobRef {
            owner_service: ratatoskr_identifiers::BlobOwner::parse("ratatoskr-telegram")?,
            ..peer
        })
        .await?;

    Box::pin(fixture.process(&run)).await?;
    Box::pin(fixture.process(&elsewhere)).await?;

    assert_eq!(fixture.outcome(&run).await?, ("succeeded".to_owned(), None));
    assert_eq!(
        fixture.outcome(&elsewhere).await?,
        ("failed".to_owned(), Some("blob_missing".to_owned())),
        "one owner's reference must not reach the bytes of the other"
    );
    fixture.database.cleanup().await?;
    Ok(())
}

/// A host without file uploads has no Platform root.
#[tokio::test]
async fn an_absent_platform_root_fails_only_the_capture_that_names_it()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::create().await?;
    let uploaded = fixture.platform_blob(TEXT_PDF).await?;
    let sent = fixture.telegram_blob("application/pdf", TEXT_PDF).await?;
    tokio::fs::remove_dir_all(fixture.platform_root.path()).await?;

    let failed = fixture.lease(&uploaded).await?;
    Box::pin(fixture.process(&failed)).await?;
    let succeeded = fixture.lease(&sent).await?;
    Box::pin(fixture.process(&succeeded)).await?;

    assert_eq!(
        fixture.outcome(&failed).await?,
        ("failed".to_owned(), Some("blob_missing".to_owned()))
    );
    assert_eq!(
        fixture.outcome(&succeeded).await?,
        ("succeeded".to_owned(), None)
    );
    assert!(
        !fixture.platform_root.path().exists(),
        "the extractor never creates a peer root"
    );
    fixture.database.cleanup().await?;
    Ok(())
}

/// The channel through which a file came is not part of its identity.
#[tokio::test]
async fn the_same_file_from_both_services_is_one_document() -> Result<(), Box<dyn std::error::Error>>
{
    let fixture = Fixture::create().await?;
    let pool = fixture.database.database.pool();
    let user = uuid::Uuid::now_v7();
    for peer in [
        fixture.telegram_blob("application/pdf", TEXT_PDF).await?,
        fixture.platform_blob(TEXT_PDF).await?,
    ] {
        fixture.queue(user, &peer).await?;
        let run = fixture.claim().await?;
        Box::pin(fixture.process(&run)).await?;
        assert_eq!(fixture.outcome(&run).await?, ("succeeded".to_owned(), None));
    }

    let documents: Vec<serde_json::Value> = sqlx::query_scalar(
        "select payload->'payload' from extractor.outbox
          where subject = 'evt.content.document.extracted.v1' order by position",
    )
    .fetch_all(pool)
    .await?;
    let [first, second] = documents.as_slice() else {
        return Err("each capture must publish its document".into());
    };
    assert!(first.pointer("/document/document_id").is_some());
    assert_eq!(first.get("document"), second.get("document"));
    assert_eq!(first.get("document_blob"), second.get("document_blob"));
    fixture.database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn blob_run_with_missing_peer_file_fails_blob_missing()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::create().await?;
    let peer = fixture.telegram_blob("application/pdf", TEXT_PDF).await?;
    let run = fixture.lease(&peer).await?;
    tokio::fs::remove_file(fixture.telegram_store()?.resolve(&peer)?).await?;

    Box::pin(fixture.process(&run)).await?;

    assert_eq!(
        fixture.outcome(&run).await?,
        ("failed".to_owned(), Some("blob_missing".to_owned()))
    );
    fixture.database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn blob_run_with_tampered_peer_bytes_fails_blob_mismatch()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::create().await?;
    let peer = fixture.telegram_blob("application/pdf", TEXT_PDF).await?;
    let run = fixture.lease(&peer).await?;
    let path = fixture.telegram_store()?.resolve(&peer)?;
    let mut tampered = tokio::fs::read(&path).await?;
    if let Some(byte) = tampered.first_mut() {
        *byte ^= 0xff;
    }
    tokio::fs::write(&path, tampered).await?;

    Box::pin(fixture.process(&run)).await?;

    assert_eq!(
        fixture.outcome(&run).await?,
        ("failed".to_owned(), Some("blob_mismatch".to_owned()))
    );
    fixture.database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn blob_run_with_unreadable_peer_file_fails_blob_unreadable()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = Fixture::create().await?;
    let peer = fixture.telegram_blob("application/pdf", TEXT_PDF).await?;
    let run = fixture.lease(&peer).await?;
    let path = fixture.telegram_store()?.resolve(&peer)?;
    tokio::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).await?;

    let outcome = Box::pin(fixture.process(&run)).await;
    // Restore access first so the temporary root can be removed whatever the assertion says.
    tokio::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).await?;
    outcome?;

    assert_eq!(
        fixture.outcome(&run).await?,
        ("failed".to_owned(), Some("blob_unreadable".to_owned()))
    );
    fixture.database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn blob_larger_than_the_pdf_input_limit_fails_parse_without_copying()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::create().await?;
    let peer = fixture.telegram_blob("application/pdf", TEXT_PDF).await?;
    let run = fixture.lease(&peer).await?;
    let mut config = ExtractorConfig::built_in(fixture.extractor_root.path());
    config.pdf.max_input_bytes = TEXT_PDF.len() - 1;

    Box::pin(fixture.process_with(&run, config)).await?;

    assert_eq!(
        fixture.outcome(&run).await?,
        ("failed".to_owned(), Some("parse".to_owned()))
    );
    assert!(
        !fixture
            .extractor_store()
            .resolve(&peer)
            .is_ok_and(|path| path.exists()),
        "an oversize peer blob must not be copied into the extractor store"
    );
    fixture.database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn blob_run_with_foreign_owner_fails_blob_owner() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::create().await?;
    let peer = fixture.telegram_blob("application/pdf", TEXT_PDF).await?;
    let foreign = BlobRef {
        owner_service: ratatoskr_identifiers::BlobOwner::parse("ratatoskr-knowledge")?,
        ..peer
    };
    let run = fixture.lease(&foreign).await?;

    Box::pin(fixture.process(&run)).await?;

    assert_eq!(
        fixture.outcome(&run).await?,
        ("failed".to_owned(), Some("blob_owner".to_owned()))
    );
    fixture.database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn blob_run_with_image_media_type_fails_unsupported_media()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::create().await?;
    let peer = fixture.telegram_blob("image/png", TEXT_PDF).await?;
    let run = fixture.lease(&peer).await?;

    Box::pin(fixture.process(&run)).await?;

    assert_eq!(
        fixture.outcome(&run).await?,
        ("failed".to_owned(), Some("unsupported_media".to_owned()))
    );
    fixture.database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn blob_pdf_without_text_layer_records_pdf_no_text_layer()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::create().await?;
    let pool = fixture.database.database.pool();
    let peer = fixture
        .telegram_blob("application/pdf", NO_TEXT_PDF)
        .await?;
    let run = fixture.lease(&peer).await?;

    Box::pin(fixture.process(&run)).await?;

    assert_eq!(
        fixture.outcome(&run).await?,
        ("failed".to_owned(), Some("pdf_no_text_layer".to_owned()))
    );
    let facts: (i64, i64, i64) = sqlx::query_as(
        "select
            (select count(*) from extractor.artifacts where run_id = $1 and kind = 'raw_source'),
            (select count(*) from extractor.fetches where run_id = $1),
            (select count(*) from extractor.outbox
              where subject = 'evt.content.document.extracted.v1')",
    )
    .bind(run.run_id)
    .fetch_one(pool)
    .await?;
    assert_eq!(
        facts,
        (1, 0, 0),
        "the raw source is kept as evidence, no fetch row exists, and no document fact is published"
    );
    // The user learns why through the public code, not through the operator-only class name.
    let report: serde_json::Value = sqlx::query_scalar(
        "select payload from extractor.outbox
          where subject = 'evt.platform.operation.reported.v1'
            and payload->'payload'->>'status' = 'failed'",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(
        report
            .pointer("/payload/error/code")
            .and_then(serde_json::Value::as_str),
        Some("content.extraction.no_text_layer")
    );
    fixture.database.cleanup().await?;
    Ok(())
}

/// The same bytes with a different claim about them.
fn claiming(
    peer: &BlobRef,
    media_type: &str,
    length_bytes: u64,
) -> Result<BlobRef, Box<dyn std::error::Error>> {
    Ok(BlobRef {
        media_type: ratatoskr_identifiers::MediaType::parse(media_type)?,
        length_bytes,
        ..peer.clone()
    })
}

#[tokio::test]
async fn a_corrected_recapture_succeeds_after_a_wrong_length_claim()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::create().await?;
    let owner = uuid::Uuid::now_v7();
    let peer = fixture.telegram_blob("application/pdf", TEXT_PDF).await?;

    fixture
        .queue(owner, &claiming(&peer, "application/pdf", 7_777)?)
        .await?;
    let wrong = fixture.claim().await?;
    Box::pin(fixture.process(&wrong)).await?;
    assert_eq!(
        fixture.outcome(&wrong).await?,
        ("failed".to_owned(), Some("blob_mismatch".to_owned()))
    );

    fixture.queue(owner, &peer).await?;
    let corrected = fixture.claim().await?;
    Box::pin(fixture.process(&corrected)).await?;
    assert_eq!(
        fixture.outcome(&corrected).await?,
        ("succeeded".to_owned(), None)
    );
    fixture.database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn a_recapture_with_a_wrong_media_type_fails_unsupported_media_even_for_a_known_digest()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::create().await?;
    let owner = uuid::Uuid::now_v7();
    let peer = fixture.telegram_blob("application/pdf", TEXT_PDF).await?;
    fixture.queue(owner, &peer).await?;
    let first = fixture.claim().await?;
    Box::pin(fixture.process(&first)).await?;
    assert_eq!(
        fixture.outcome(&first).await?,
        ("succeeded".to_owned(), None)
    );

    fixture
        .queue(owner, &claiming(&peer, "image/png", peer.length_bytes)?)
        .await?;
    let again = fixture.claim().await?;
    Box::pin(fixture.process(&again)).await?;

    assert_eq!(
        fixture.outcome(&again).await?,
        ("failed".to_owned(), Some("unsupported_media".to_owned()))
    );
    fixture.database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn a_recapture_with_a_wrong_length_fails_blob_mismatch_even_for_a_known_digest()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::create().await?;
    let owner = uuid::Uuid::now_v7();
    let peer = fixture.telegram_blob("application/pdf", TEXT_PDF).await?;
    fixture.queue(owner, &peer).await?;
    let first = fixture.claim().await?;
    Box::pin(fixture.process(&first)).await?;
    assert_eq!(
        fixture.outcome(&first).await?,
        ("succeeded".to_owned(), None)
    );

    fixture
        .queue(owner, &claiming(&peer, "application/pdf", 999_999)?)
        .await?;
    let again = fixture.claim().await?;
    Box::pin(fixture.process(&again)).await?;

    assert_eq!(
        fixture.outcome(&again).await?,
        ("failed".to_owned(), Some("blob_mismatch".to_owned()))
    );
    fixture.database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn two_runs_of_one_digest_verify_against_their_own_claims()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::create().await?;
    let owner = uuid::Uuid::now_v7();
    let peer = fixture.telegram_blob("application/pdf", TEXT_PDF).await?;
    // Both commands are queued before either run is claimed.
    fixture
        .queue(owner, &claiming(&peer, "application/pdf", 7_777)?)
        .await?;
    fixture.queue(owner, &peer).await?;

    let wrong = fixture.claim().await?;
    let right = fixture.claim().await?;
    Box::pin(fixture.process(&wrong)).await?;
    Box::pin(fixture.process(&right)).await?;

    assert_eq!(
        fixture.outcome(&wrong).await?,
        ("failed".to_owned(), Some("blob_mismatch".to_owned()))
    );
    assert_eq!(
        fixture.outcome(&right).await?,
        ("succeeded".to_owned(), None)
    );
    fixture.database.cleanup().await?;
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
