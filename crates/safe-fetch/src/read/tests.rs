use bytes::Bytes;
use extractor_blob_store::BlobStore;
use extractor_core::ExtractorConfig;
use extractor_test_support::{ScriptedResponse, ScriptedServer, TemporaryBlobRoot};
use http::{HeaderValue, StatusCode, header};

use super::{ReadOutcome, ReadRequest, Validators};
use crate::{SafeFetchError, SafeFetcher};

struct Fixture {
    server: ScriptedServer,
    root: TemporaryBlobRoot,
    fetcher: SafeFetcher,
}

async fn fixture(responses: Vec<ScriptedResponse>) -> Result<Fixture, Box<dyn std::error::Error>> {
    let server = ScriptedServer::start(responses).await?;
    let root = TemporaryBlobRoot::create().await?;
    let mut config = ExtractorConfig::built_in(root.path()).fetch;
    config.allowed_ports = vec![server.port(), 80];
    let fetcher = SafeFetcher::new_for_test(config, BlobStore::new(root.path()))?;
    Ok(Fixture {
        server,
        root,
        fetcher,
    })
}

fn request(url: String, etag: Option<&str>) -> ReadRequest {
    ReadRequest {
        url,
        validators: Validators {
            etag: etag.map(str::to_owned),
            last_modified: None,
        },
    }
}

#[tokio::test]
async fn a_read_returns_the_body_and_leaves_no_file() -> Result<(), Box<dyn std::error::Error>> {
    let Fixture {
        server,
        root,
        fetcher,
    } = fixture(vec![
        ScriptedResponse::redirect("/feed.xml"),
        ScriptedResponse::chunks([Bytes::from_static(b"<rss "), Bytes::from_static(b"/>")])
            .with_header(header::ETAG, HeaderValue::from_static("\"one\""))
            .with_header(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/rss+xml; charset=windows-1251"),
            ),
    ])
    .await?;

    let outcome = fetcher
        .read_inner(request(server.uri("/feed"), None), false)
        .await?;

    let ReadOutcome::Body(body) = outcome else {
        return Err(format!("got {outcome:?}").into());
    };
    assert_eq!(body.bytes, Bytes::from_static(b"<rss />"));
    assert_eq!(body.final_url.as_str(), server.uri("/feed.xml"));
    assert_eq!(
        body.content_type.as_deref(),
        Some("application/rss+xml; charset=windows-1251")
    );
    assert_eq!(body.validators.etag.as_deref(), Some("\"one\""));
    assert!(std::fs::read_dir(root.path())?.next().is_none());
    Ok(())
}

#[tokio::test]
async fn current_validators_end_the_read_without_a_body() -> Result<(), Box<dyn std::error::Error>>
{
    let not_modified = ScriptedResponse::chunks([]).with_status(StatusCode::NOT_MODIFIED);
    let Fixture {
        server, fetcher, ..
    } = fixture(vec![not_modified.clone(), not_modified]).await?;

    let outcome = fetcher
        .read_inner(request(server.uri("/feed"), Some("\"one\"")), false)
        .await?;
    assert!(
        matches!(&outcome, ReadOutcome::NotModified { validators: kept, .. } if kept.etag.as_deref() == Some("\"one\"")),
        "got {outcome:?}"
    );
    let sent = server.requests().await;
    assert_eq!(sent[0].headers[header::IF_NONE_MATCH], "\"one\"");

    let unasked = fetcher
        .read_inner(request(server.uri("/feed"), None), false)
        .await;
    assert!(
        matches!(unasked, Err(SafeFetchError::CacheIntegrity)),
        "got {unasked:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_read_keeps_the_lower_body_limit() -> Result<(), Box<dyn std::error::Error>> {
    let Fixture {
        server, fetcher, ..
    } = fixture(vec![
        ScriptedResponse::chunks([Bytes::from(vec![b'x'; 40]), Bytes::from(vec![b'x'; 40])]),
        ScriptedResponse::chunks([Bytes::from(vec![b'x'; 64])]),
    ])
    .await?;
    let small = fetcher.with_body_limit(64);

    let over = small
        .read_inner(request(server.uri("/feed"), None), false)
        .await;
    assert!(
        matches!(over, Err(SafeFetchError::WireBodyTooLarge)),
        "got {over:?}"
    );
    let at_limit = small
        .read_inner(request(server.uri("/feed"), None), false)
        .await?;
    assert!(matches!(at_limit, ReadOutcome::Body(body) if body.bytes.len() == 64));
    Ok(())
}

#[tokio::test]
async fn a_read_never_reaches_a_private_address() -> Result<(), Box<dyn std::error::Error>> {
    let Fixture {
        server, fetcher, ..
    } = fixture(vec![ScriptedResponse::redirect("http://127.0.0.2/feed")]).await?;

    let redirected = fetcher
        .read_inner(request(server.uri("/feed"), None), false)
        .await;
    assert!(
        matches!(redirected, Err(SafeFetchError::AddressPolicy)),
        "got {redirected:?}"
    );
    let direct = fetcher.read(request(server.uri("/feed"), None)).await;
    assert!(
        matches!(direct, Err(SafeFetchError::AddressPolicy)),
        "got {direct:?}"
    );
    assert_eq!(server.request_count(), 1);
    Ok(())
}
