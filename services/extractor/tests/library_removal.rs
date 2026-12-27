//! The internal routes that remove a document of the library and ask for a removed address.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use extractor_blob_store::BlobStore;
use extractor_eventing::{
    CompletedFetch, claim_queued_run, complete_document, consume_capture, store_document_ir,
};
use extractor_persistence::test_support::TestDatabase;
use extractor_service::{
    AdmissionController, REMOVAL_ROUTE, REMOVED_ADDRESS_ROUTE, StoreGate, library_router,
    sweep_files,
};
use extractor_test_support::capture::CaptureCommandJson;
use extractor_test_support::{MAX_EVENT_BYTES, TemporaryBlobRoot};
use ratatoskr_document_contracts::DocumentAddress;
use ratatoskr_identifiers::BlobRef;
use secrecy::SecretString;
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

const SECRET: &str = "0123456789abcdef0123456789abcdef";
const SUBJECT: &str = "cmd.content.capture.requested.v1";
const ADDRESS: &str = "https://example.org/raven";
const PAGE: &str = "The raven flies over the town each morning and tells its keeper in the evening \
    everything that it saw and heard on the square and at the river.";
/// Later than every row, which has the time of the database.
const LATEST: &str = "2098-01-01T00:00:00Z";
/// When every capture is sent that does not say otherwise.
const AFTER_LATEST: &str = "2099-01-01T00:00:00Z";
const EARLIEST: &str = "2020-01-01T00:00:00Z";

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture {
    database: TestDatabase,
    root: TemporaryBlobRoot,
    store: BlobStore,
    gate: StoreGate,
    router: axum::Router,
}

impl Fixture {
    async fn create() -> Result<Self, Box<dyn std::error::Error>> {
        let database = TestDatabase::create().await?;
        let root = TemporaryBlobRoot::create().await?;
        let store = BlobStore::new(root.path());
        store.prepare().await?;
        let gate = StoreGate::default();
        let router = library_router(
            database.database.pool().clone(),
            store.clone(),
            gate.clone(),
            AdmissionController::new(),
            Arc::new(SecretString::from(SECRET)),
        );
        Ok(Self {
            database,
            root,
            store,
            gate,
            router,
        })
    }

    async fn queue(&self, owner: Uuid, address: &str, producer: &str) -> TestResult {
        self.queue_sent(owner, address, producer, AFTER_LATEST)
            .await
    }

    async fn queue_sent(
        &self,
        owner: Uuid,
        address: &str,
        producer: &str,
        sent: &str,
    ) -> TestResult {
        let mut command = CaptureCommandJson::url(address)
            .with_idempotency(&format!("capture-{}", Uuid::now_v7()));
        command.tenant_user = owner;
        producer.clone_into(&mut command.producer);
        let mut command = command.to_value();
        *command.get_mut("issued_at").ok_or("no time")? = json!(sent);
        let command = serde_json::to_vec(&command)?;
        consume_capture(self.database.database.pool(), SUBJECT, &command).await?;
        Ok(())
    }

    /// Captures a page with `text` and completes its run. Returns the document.
    async fn capture(
        &self,
        owner: Uuid,
        address: &str,
        text: &str,
    ) -> Result<Uuid, Box<dyn std::error::Error>> {
        self.queue(owner, address, "ratatoskr-platform").await?;
        let pool = self.database.database.pool();
        let run = claim_queued_run(pool, "test", 60, MAX_EVENT_BYTES)
            .await?
            .ok_or("no queued run")?;
        let html = format!(
            "<!doctype html><html><head><title>Raven</title></head><body><article>\
             <h1>Raven</h1><p>{text}</p></article></body></html>"
        );
        let raw = self.put(&html).await?;
        let extraction = extractor_document_ir::from_html(
            extractor_document_ir::HtmlDocumentInput {
                owner: run.owner,
                source_address: DocumentAddress::parse(address)?,
                source_blob: raw.clone(),
                transport_charset: Some("UTF-8"),
                bytes: html.as_bytes(),
            },
            extractor_document_ir::ParseLimits {
                max_input_bytes: 65_536,
                max_dom_nodes: 1_000,
            },
        )?;
        let ir = store_document_ir(&self.store, &extraction.document).await?;
        let fetch = CompletedFetch {
            raw_blob: &raw,
            final_url: address,
            http_status: 200,
            media_type: "text/html",
            declared_charset: None,
            wire_bytes: raw.length_bytes,
            decoded_bytes: raw.length_bytes,
            attempts: 1,
            cache_outcome: "fresh",
            etag: None,
            last_modified: None,
        };
        complete_document(
            pool,
            &run,
            &extraction.document,
            &ir,
            &fetch,
            &extraction.candidates,
            &[],
        )
        .await?;
        Ok(extraction.document.document_id.0)
    }

    async fn put(&self, text: &str) -> Result<BlobRef, Box<dyn std::error::Error>> {
        let bytes = bytes::Bytes::from(text.to_owned());
        let stream = futures_util::stream::iter([Ok::<_, std::io::Error>(bytes)]);
        Ok(self.store.store("text/html", stream).await?)
    }

    async fn remove(
        &self,
        owner: Uuid,
        document: Uuid,
        requested_at: &str,
    ) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
        let body = json!({"tenant": format!("user:{owner}"), "document_id": document,
                          "requested_at": requested_at});
        self.send(REMOVAL_ROUTE, Some(SECRET), &body).await
    }

    async fn is_removed(
        &self,
        owner: Uuid,
        address: &str,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        let body = json!({"tenant": format!("user:{owner}"), "url": address});
        let (status, answer) = self
            .send(REMOVED_ADDRESS_ROUTE, Some(SECRET), &body)
            .await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let removed = answer.get("removed").and_then(Value::as_bool);
        Ok(removed.ok_or("no answer")?)
    }

    async fn send(
        &self,
        route: &str,
        secret: Option<&str>,
        body: &Value,
    ) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
        let mut request = Request::post(route);
        if let Some(secret) = secret {
            request = request.header(header::AUTHORIZATION, format!("Bearer {secret}"));
        }
        let request = request.body(Body::from(body.to_string()))?;
        let response = self.router.clone().oneshot(request).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 65_536).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }

    async fn rows(&self, table: &str) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "select count(*) from extractor.{table}"
        )))
        .fetch_one(self.database.database.pool())
        .await
    }

    fn files(&self) -> usize {
        files(&self.root.path().join("sha256")).len()
    }
}

fn files(directory: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(directory).into_iter().flatten().flatten();
    entries
        .flat_map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                files(&path)
            } else {
                vec![path]
            }
        })
        .collect()
}

fn state(name: &str) -> (StatusCode, Value) {
    (StatusCode::OK, json!({ "state": name }))
}

#[tokio::test]
async fn a_removed_document_leaves_no_row_and_no_file() -> TestResult {
    let fixture = Fixture::create().await?;
    let (owner, other) = (Uuid::now_v7(), Uuid::now_v7());
    let document = fixture.capture(owner, ADDRESS, PAGE).await?;
    fixture.capture(owner, ADDRESS, PAGE).await?;
    let kept = fixture.capture(other, ADDRESS, PAGE).await?;
    assert_ne!(document, kept);
    // The page is one file for both users. The documents are two.
    assert_eq!(fixture.files(), 3);

    // The document of another user is not there for this one.
    assert_eq!(
        fixture.remove(other, document, LATEST).await?,
        state("removed")
    );
    assert_eq!(fixture.rows("extraction_runs").await?, 3);

    assert_eq!(
        fixture.remove(owner, document, LATEST).await?,
        state("removed")
    );
    for table in ["sources", "extraction_runs", "fetches"] {
        assert_eq!(fixture.rows(table).await?, 1, "{table}");
    }
    assert_eq!(fixture.rows("artifacts").await?, 2);
    assert_eq!(
        fixture.files(),
        2,
        "the other user keeps the page and the document"
    );

    assert_eq!(fixture.remove(other, kept, LATEST).await?, state("removed"));
    for table in [
        "sources",
        "extraction_runs",
        "fetches",
        "artifacts",
        "candidates",
        "blob_erasure_queue",
    ] {
        assert_eq!(fixture.rows(table).await?, 0, "{table}");
    }
    assert_eq!(fixture.files(), 0);
    // A second request finds nothing left to do.
    assert_eq!(
        fixture.remove(owner, document, LATEST).await?,
        state("removed")
    );
    fixture.database.cleanup().await?;
    Ok(())
}

/// A page whose text changed is another item, and it stays. A feed must not bring the deleted text back,
/// so the address is blocked all the same.
#[tokio::test]
async fn another_document_of_the_address_stays() -> TestResult {
    let fixture = Fixture::create().await?;
    let owner = Uuid::now_v7();
    let old = fixture.capture(owner, ADDRESS, PAGE).await?;
    let changed = PAGE.replace("morning", "night");
    let new = fixture.capture(owner, ADDRESS, &changed).await?;
    assert_ne!(old, new);

    assert_eq!(fixture.remove(owner, old, LATEST).await?, state("removed"));

    assert_eq!(fixture.rows("extraction_runs").await?, 1);
    assert_eq!(fixture.files(), 2);
    assert!(fixture.is_removed(owner, ADDRESS).await?);
    fixture.database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn a_removed_address_stays_away_until_the_user_sends_it() -> TestResult {
    let fixture = Fixture::create().await?;
    let owner = Uuid::now_v7();
    let document = fixture.capture(owner, ADDRESS, PAGE).await?;
    assert!(!fixture.is_removed(owner, ADDRESS).await?);
    fixture.remove(owner, document, LATEST).await?;

    // Every spelling of the address that a capture would read as the same one.
    assert!(fixture.is_removed(owner, ADDRESS).await?);
    assert!(
        fixture
            .is_removed(owner, "HTTPS://EXAMPLE.org:443/raven#top")
            .await?
    );
    assert!(
        !fixture
            .is_removed(owner, "https://example.org/crow")
            .await?
    );
    assert!(!fixture.is_removed(Uuid::now_v7(), ADDRESS).await?);
    assert!(!fixture.is_removed(owner, "no address").await?);

    // Neither a link in a synchronized post brings it back, nor a capture from before the deletion.
    for (producer, sent) in [
        ("ratatoskr-x", AFTER_LATEST),
        ("ratatoskr-platform", EARLIEST),
    ] {
        fixture.queue_sent(owner, ADDRESS, producer, sent).await?;
    }
    let pool = fixture.database.database.pool();
    let ended: Vec<String> = sqlx::query_scalar("select status from extractor.extraction_runs")
        .fetch_all(pool)
        .await?;
    assert_eq!(ended, ["cancelled", "cancelled"]);
    let reported: i64 = sqlx::query_scalar(
        "select count(*) from extractor.outbox where payload->'payload'->>'status' = 'cancelled'",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(reported, 2);
    assert!(fixture.is_removed(owner, ADDRESS).await?);

    fixture.capture(owner, ADDRESS, PAGE).await?;
    assert!(!fixture.is_removed(owner, ADDRESS).await?);
    fixture.database.cleanup().await?;
    Ok(())
}

/// A restore opens old removals again. They must not touch what the user captured later.
#[tokio::test]
async fn an_old_request_leaves_a_later_capture() -> TestResult {
    let fixture = Fixture::create().await?;
    let owner = Uuid::now_v7();
    let document = fixture.capture(owner, ADDRESS, PAGE).await?;

    assert_eq!(
        fixture.remove(owner, document, EARLIEST).await?,
        state("removed")
    );

    assert_eq!(fixture.rows("extraction_runs").await?, 1);
    assert_eq!(fixture.files(), 2);
    assert!(!fixture.is_removed(owner, ADDRESS).await?);
    fixture.database.cleanup().await?;
    Ok(())
}

/// A capture from before the request can still end with the same document.
#[tokio::test]
async fn a_removal_waits_for_the_earlier_captures_of_the_user() -> TestResult {
    let fixture = Fixture::create().await?;
    let (owner, other) = (Uuid::now_v7(), Uuid::now_v7());
    let document = fixture.capture(owner, ADDRESS, PAGE).await?;
    fixture.queue(other, ADDRESS, "ratatoskr-platform").await?;
    fixture
        .queue(owner, "https://example.org/other", "ratatoskr-platform")
        .await?;

    assert_eq!(
        fixture.remove(owner, document, LATEST).await?,
        state("pending")
    );
    assert_eq!(fixture.files(), 2);

    sqlx::query(
        "update extractor.extraction_runs
            set status = 'cancelled', completed_at = now() where owner_id = $1 and status = 'queued'",
    )
    .bind(owner)
    .execute(fixture.database.database.pool())
    .await?;
    assert_eq!(
        fixture.remove(owner, document, LATEST).await?,
        state("removed")
    );
    assert_eq!(fixture.files(), 0);
    fixture.database.cleanup().await?;
    Ok(())
}

/// A run stores its files before it writes their rows, so no file is erased while one works. The rows
/// of the document do not wait for it.
#[tokio::test]
async fn a_removal_waits_for_the_run_that_stores() -> TestResult {
    let fixture = Fixture::create().await?;
    let owner = Uuid::now_v7();
    let document = fixture.capture(owner, ADDRESS, PAGE).await?;
    let run = fixture.gate.storing().await;

    let answer = tokio::time::timeout(
        Duration::from_secs(10),
        fixture.remove(owner, document, LATEST),
    )
    .await??;
    assert_eq!(answer, state("pending"));
    assert_eq!(fixture.rows("extraction_runs").await?, 0);
    assert!(fixture.is_removed(owner, ADDRESS).await?);
    assert_eq!(fixture.files(), 2);

    drop(run);
    assert_eq!(
        fixture.remove(owner, document, LATEST).await?,
        state("removed")
    );
    assert_eq!(fixture.files(), 0);
    fixture.database.cleanup().await?;
    Ok(())
}

/// The rows are gone, but the file cannot be removed. The answer says so until it is gone.
#[tokio::test]
async fn a_removal_is_complete_only_without_the_files() -> TestResult {
    let fixture = Fixture::create().await?;
    let owner = Uuid::now_v7();
    let document = fixture.capture(owner, ADDRESS, PAGE).await?;
    let file = files(&fixture.root.path().join("sha256")).remove(0);
    std::fs::remove_file(&file)?;
    std::fs::create_dir(&file)?;

    assert_eq!(
        fixture.remove(owner, document, LATEST).await?,
        state("pending")
    );
    assert_eq!(fixture.rows("artifacts").await?, 0);
    assert_eq!(fixture.rows("blob_erasure_queue").await?, 1);

    std::fs::remove_dir(&file)?;
    assert_eq!(
        fixture.remove(owner, document, LATEST).await?,
        state("removed")
    );
    assert_eq!(fixture.rows("blob_erasure_queue").await?, 0);
    fixture.database.cleanup().await?;
    Ok(())
}

/// A restore opens an old removal again after the user sent the page once more.
#[tokio::test]
async fn an_address_with_a_later_capture_is_not_blocked() -> TestResult {
    let fixture = Fixture::create().await?;
    let owner = Uuid::now_v7();
    let document = fixture.capture(owner, ADDRESS, PAGE).await?;
    let changed = PAGE.replace("morning", "night");
    fixture.capture(owner, ADDRESS, &changed).await?;
    sqlx::query(
        "update extractor.extraction_runs set queued_at = '2097-01-01' where document_id = $1",
    )
    .bind(document)
    .execute(fixture.database.database.pool())
    .await?;
    sqlx::query(
        "update extractor.extraction_runs set queued_at = '2098-06-01' where document_id <> $1",
    )
    .bind(document)
    .execute(fixture.database.database.pool())
    .await?;

    let answer = fixture.remove(owner, document, LATEST).await?;
    assert_eq!(answer, state("removed"));
    assert_eq!(fixture.rows("extraction_runs").await?, 1);
    assert!(!fixture.is_removed(owner, ADDRESS).await?);
    fixture.database.cleanup().await?;
    Ok(())
}

/// The process erases what a removal left, also when nobody sends the request again.
#[tokio::test]
async fn the_sweep_finishes_a_removal() -> TestResult {
    let fixture = Fixture::create().await?;
    let owner = Uuid::now_v7();
    let document = fixture.capture(owner, ADDRESS, PAGE).await?;
    let pool = fixture.database.database.pool();
    let run = fixture.gate.storing().await;
    fixture.remove(owner, document, LATEST).await?;
    assert!(!sweep_files(pool, &fixture.store, &fixture.gate).await?);
    assert_eq!(fixture.files(), 2);

    drop(run);
    assert!(sweep_files(pool, &fixture.store, &fixture.gate).await?);
    assert_eq!(fixture.files(), 0);
    assert_eq!(fixture.rows("blob_erasure_queue").await?, 0);
    fixture.database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn a_wrong_request_is_refused() -> TestResult {
    let fixture = Fixture::create().await?;
    let good = json!({"tenant": format!("user:{}", Uuid::now_v7()), "document_id": Uuid::now_v7(),
                      "requested_at": LATEST});
    for secret in [None, Some("wrong")] {
        let answer = fixture.send(REMOVAL_ROUTE, secret, &good).await?;
        assert_eq!(
            answer,
            (StatusCode::UNAUTHORIZED, json!({"error": "unauthorized"}))
        );
    }
    for (field, value) in [
        ("tenant", json!("somebody")),
        ("document_id", json!("no id")),
        ("requested_at", json!("yesterday")),
        ("unknown", json!(1)),
    ] {
        let mut body = good.clone();
        body[field] = value;
        let answer = fixture.send(REMOVAL_ROUTE, Some(SECRET), &body).await?;
        assert_eq!(
            answer,
            (StatusCode::BAD_REQUEST, json!({"error": "invalid_request"})),
            "{field}"
        );
    }
    fixture.database.cleanup().await?;
    Ok(())
}
