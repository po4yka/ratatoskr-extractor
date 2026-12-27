//! The internal route that reads one feed.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use bytes::Bytes;
use extractor_blob_store::BlobStore;
use extractor_core::ExtractorConfig;
use extractor_safe_fetch::SafeFetcher;
use extractor_service::{AdmissionController, FEED_READ_ROUTE, feed_reader_router};
use extractor_test_support::{ScriptedResponse, ScriptedServer, TemporaryBlobRoot};
use secrecy::SecretString;
use serde_json::{Value, json};
use tower::ServiceExt as _;

const SECRET: &str = "0123456789abcdef0123456789abcdef";
const FEED: &str = "<rss><channel><title>T</title><link>https://example.org/</link>\
    <item><guid>1</guid><title>One</title><link>/1</link>\
    <pubDate>Tue, 10 Dec 2024 10:00:00 GMT</pubDate></item></channel></rss>";

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture {
    server: ScriptedServer,
    root: TemporaryBlobRoot,
    router: axum::Router,
    admission: AdmissionController,
}

impl Fixture {
    async fn new(responses: Vec<ScriptedResponse>) -> Result<Self, Box<dyn std::error::Error>> {
        let server = ScriptedServer::start(responses).await?;
        let root = TemporaryBlobRoot::create().await?;
        let mut config = ExtractorConfig::built_in(root.path()).fetch;
        config.allowed_ports = vec![server.port(), 80];
        config.max_retries = 1;
        let fetcher = SafeFetcher::new_for_test(config, BlobStore::new(root.path()))?;
        let admission = AdmissionController::new();
        let router = feed_reader_router(
            &fetcher,
            admission.clone(),
            Arc::new(SecretString::from(SECRET)),
        );
        Ok(Self {
            server,
            root,
            router,
            admission,
        })
    }

    /// The test server under a name, because an address on loopback is refused.
    fn uri(&self, path: &str) -> String {
        self.server.uri(path).replace("127.0.0.1", "localhost")
    }

    async fn read(&self, body: &Value) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
        self.send(Some(&format!("Bearer {SECRET}")), body.to_string())
            .await
    }

    async fn send(
        &self,
        authorization: Option<&str>,
        body: String,
    ) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
        let mut request = Request::post(FEED_READ_ROUTE);
        if let Some(value) = authorization {
            request = request.header(header::AUTHORIZATION, value);
        }
        let response = self
            .router
            .clone()
            .oneshot(request.body(Body::from(body))?)
            .await?;
        let status = response.status();
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = axum::body::to_bytes(response.into_body(), 4 * 1_024 * 1_024).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }
}

fn body(source: &str) -> ScriptedResponse {
    ScriptedResponse::chunks([Bytes::from(source.to_owned())])
}

#[tokio::test]
async fn a_feed_becomes_entries_and_nothing_is_stored() -> TestResult {
    let fixture = Fixture::new(vec![
        body(FEED)
            .with_header(header::ETAG, HeaderValue::from_static("W/\"v1\""))
            .with_header(
                header::LAST_MODIFIED,
                HeaderValue::from_str(&"x".repeat(2_000))?,
            ),
    ])
    .await?;

    let (status, answer) = fixture.read(&json!({"url": fixture.uri("/feed")})).await?;

    assert_eq!(status, StatusCode::OK);
    let id = answer["entries"][0]["id"].clone();
    assert_eq!(id.as_str().map(str::len), Some(64));
    assert_eq!(
        answer,
        json!({
            "result": "feed",
            "feed": {
                "url": fixture.uri("/feed"),
                "format": "rss",
                "title": "T",
                "site_url": "https://example.org/",
                "moved_permanently": false,
            },
            "validators": {"etag": "W/\"v1\""},
            "entries": [{
                "id": id,
                "url": "https://example.org/1",
                "title": "One",
                "published_at": "2024-12-10T10:00:00Z",
            }],
            "truncated": false,
            "skipped": 0,
        })
    );
    assert!(std::fs::read_dir(fixture.root.path())?.next().is_none());
    Ok(())
}

#[tokio::test]
async fn validators_travel_both_ways() -> TestResult {
    let fixture = Fixture::new(vec![
        ScriptedResponse::chunks([]).with_status(StatusCode::NOT_MODIFIED),
    ])
    .await?;
    let date = "Tue, 10 Dec 2024 10:00:00 GMT";

    let (status, answer) = fixture
        .read(&json!({"url": fixture.uri("/feed"), "etag": "\"v1\"", "last_modified": date}))
        .await?;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        answer,
        json!({"result": "not_modified", "validators": {"etag": "\"v1\"", "last_modified": date}})
    );
    let sent = fixture.server.requests().await;
    assert_eq!(sent[0].headers[header::IF_NONE_MATCH], "\"v1\"");
    assert_eq!(sent[0].headers[header::IF_MODIFIED_SINCE], date);
    Ok(())
}

#[tokio::test]
async fn a_web_page_answers_with_its_feeds_and_none_is_fetched() -> TestResult {
    let fixture = Fixture::new(vec![body(
        "<!doctype html><title>x</title><link rel=alternate type=application/atom+xml href=/a.xml title=All>",
    )])
    .await?;
    let (_, answer) = fixture.read(&json!({"url": fixture.uri("/")})).await?;
    // The port of the test server is outside the ports of a public address.
    assert_eq!(answer, json!({"result": "failed", "class": "not_a_feed"}));

    let fixture = Fixture::new(vec![body(
        "<!doctype html><base href=https://example.org/><link rel=alternate type=application/atom+xml href=/a.xml title=All>",
    )])
    .await?;
    let (status, answer) = fixture.read(&json!({"url": fixture.uri("/")})).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        answer,
        json!({
            "result": "feeds_found",
            "feeds": [{"url": "https://example.org/a.xml", "title": "All", "format": "atom"}],
        })
    );
    assert_eq!(fixture.server.request_count(), 1);
    Ok(())
}

#[tokio::test]
async fn each_failure_has_its_class() -> TestResult {
    let fixture = Fixture::new(vec![
        ScriptedResponse::redirect("http://127.0.0.2/feed"),
        ScriptedResponse::chunks([]).with_status(StatusCode::GONE),
        body("just text"),
        body("<rss><channel><![CDATA["),
        body("<!DOCTYPE rss [<!ENTITY a 'a'>]><rss/>"),
        ScriptedResponse::redirect("ftp://example.org/"),
        body(&"x".repeat(8 * 1_024 * 1_024 + 1)),
        body(FEED).with_header(header::CONTENT_ENCODING, HeaderValue::from_static("gzip")),
    ])
    .await?;
    let local = fixture.uri("/feed");
    let failed = |class: &str| json!({"result": "failed", "class": class});
    for (url, expected) in [
        ("http://127.0.0.1/feed", failed("address_denied")),
        ("http://[::ffff:10.0.0.1]/feed", failed("address_denied")),
        ("file:///etc/passwd", failed("url_invalid")),
        ("https://user:secret@example.org/", failed("url_invalid")),
        ("https://example.org:8443/", failed("url_invalid")),
        (&local, failed("address_denied")),
        (
            &local,
            json!({"result": "failed", "class": "http_status", "status": 410}),
        ),
        (&local, failed("not_a_feed")),
        (&local, failed("malformed")),
        (&local, failed("unsafe_document")),
        (&local, failed("redirect")),
        (&local, failed("too_large")),
        (&local, failed("malformed")),
    ] {
        let (status, answer) = fixture.read(&json!({"url": url})).await?;
        assert_eq!((status, answer), (StatusCode::OK, expected), "{url}");
    }
    Ok(())
}

#[tokio::test]
async fn a_caller_without_the_secret_causes_no_request() -> TestResult {
    let fixture = Fixture::new(vec![body(FEED)]).await?;
    let request = json!({"url": fixture.uri("/feed")}).to_string();
    for authorization in [
        None,
        Some(""),
        Some("Bearer "),
        Some("Bearer 0123456789abcdef0123456789abcdeX"),
        Some("Bearer 0123456789abcdef0123456789abcdef0"),
        Some(SECRET),
    ] {
        let answer = fixture.send(authorization, request.clone()).await?;
        assert_eq!(
            answer,
            (StatusCode::UNAUTHORIZED, json!({"error": "unauthorized"})),
            "{authorization:?}"
        );
    }
    assert_eq!(fixture.server.request_count(), 0);
    Ok(())
}

#[tokio::test]
async fn a_bad_request_is_refused_before_the_network() -> TestResult {
    let fixture = Fixture::new(vec![]).await?;
    let authorization = format!("Bearer {SECRET}");
    for request in [
        "{".to_owned(),
        json!({}).to_string(),
        json!({"url": "https://example.org/", "headers": {"Cookie": "a"}}).to_string(),
        json!({"url": "https://example.org/", "etag": "x".repeat(1_025)}).to_string(),
        json!({"url": "https://example.org/", "etag": "a\r\nCookie: b"}).to_string(),
    ] {
        let answer = fixture.send(Some(&authorization), request.clone()).await?;
        assert_eq!(
            answer,
            (StatusCode::BAD_REQUEST, json!({"error": "invalid_request"})),
            "{request}"
        );
    }
    let answer = fixture
        .send(Some(&authorization), " ".repeat(16 * 1_024 + 1))
        .await?;
    assert_eq!(
        answer,
        (
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({"error": "request_too_large"})
        )
    );
    Ok(())
}

#[tokio::test]
async fn a_fifth_read_and_a_stopping_process_answer_busy() -> TestResult {
    let gate = Arc::new(tokio::sync::Notify::new());
    let fixture = Fixture::new(
        (0..4)
            .map(|_| body(FEED).stall_until(Arc::clone(&gate)))
            .collect(),
    )
    .await?;
    let request = json!({"url": fixture.uri("/feed")});
    let busy = (StatusCode::SERVICE_UNAVAILABLE, json!({"error": "busy"}));
    let four = async {
        tokio::join!(
            fixture.read(&request),
            fixture.read(&request),
            fixture.read(&request),
            fixture.read(&request),
        )
    };
    let fifth = async {
        fixture.server.wait_for_requests(4).await;
        let answer = fixture.read(&request).await;
        gate.notify_waiters();
        answer
    };
    let (four, fifth) = tokio::join!(four, fifth);
    assert_eq!(fifth?, busy);
    for answer in [four.0?, four.1?, four.2?, four.3?] {
        assert_eq!(answer.1["result"], "feed");
    }

    let shutdown = extractor_service::ShutdownCoordinator::new(
        extractor_service::RuntimeHealth::new(ratatoskr_service_runtime::Readiness::new()),
        fixture.admission.clone(),
        std::time::Duration::from_secs(1),
    );
    shutdown.shutdown().await;
    assert_eq!(fixture.read(&request).await?, busy);
    assert_eq!(fixture.server.request_count(), 4);
    Ok(())
}

fn with(response: ScriptedResponse, name: header::HeaderName, value: &str) -> ScriptedResponse {
    response.with_header(
        name,
        HeaderValue::from_str(value).unwrap_or(HeaderValue::from_static("")),
    )
}

#[tokio::test]
async fn only_permanent_redirects_say_that_the_feed_moved() -> TestResult {
    let hop = |status, target: &str| ScriptedResponse::redirect(target).with_status(status);
    let (moved, permanent) = (
        StatusCode::MOVED_PERMANENTLY,
        StatusCode::PERMANENT_REDIRECT,
    );
    let fixture = Fixture::new(vec![
        hop(moved, "/b"),
        hop(permanent, "/c"),
        body(FEED),
        hop(moved, "/b"),
        hop(StatusCode::FOUND, "/c"),
        body(FEED),
        body(FEED),
    ])
    .await?;
    for (path, end, expected) in [("/a", "/c", true), ("/a", "/c", false), ("/a", "/a", false)] {
        let (_, answer) = fixture.read(&json!({"url": fixture.uri(path)})).await?;
        assert_eq!(answer["feed"]["moved_permanently"], json!(expected));
        assert_eq!(answer["feed"]["url"], json!(fixture.uri(end)));
    }
    Ok(())
}

#[tokio::test]
async fn an_answer_says_when_to_read_again() -> TestResult {
    let ttl = FEED.replace("<title>T</title>", "<title>T</title><ttl>60</ttl>");
    let cached = |response, value: &str| with(response, header::CACHE_CONTROL, value);
    let unchanged = || ScriptedResponse::chunks([]).with_status(StatusCode::NOT_MODIFIED);
    let fixture = Fixture::new(vec![
        cached(body(&ttl), "public, max-age=7200"),
        cached(body(&ttl), "max-age=\"60\""),
        cached(body(FEED), "Max-Age=9999999999"),
        cached(body(FEED), "max-age=0"),
        cached(unchanged(), "private,max-age=900"),
        unchanged(),
    ])
    .await?;
    for expected in [
        json!(7_200),
        json!(3_600),
        json!(604_800),
        Value::Null,
        json!(900),
        Value::Null,
    ] {
        let request = json!({"url": fixture.uri("/feed"), "etag": "\"v1\""});
        let (_, answer) = fixture.read(&request).await?;
        assert_eq!(answer["refresh_hint_seconds"], expected, "{answer}");
    }
    Ok(())
}

#[tokio::test]
async fn a_server_that_asks_to_wait_is_not_asked_again() -> TestResult {
    let refused = |value: &str| {
        let response = ScriptedResponse::chunks([]).with_status(StatusCode::TOO_MANY_REQUESTS);
        with(response, header::RETRY_AFTER, value)
    };
    let fixture = Fixture::new(vec![
        refused("3600"),
        refused("99999999999"),
        refused("Fri, 01 Jan 2100 00:00:00 GMT"),
        with(
            ScriptedResponse::chunks([]).with_status(StatusCode::NOT_FOUND),
            header::RETRY_AFTER,
            "later",
        ),
    ])
    .await?;
    let started = std::time::Instant::now();
    for (status, expected) in [
        (429, json!(3_600)),
        (429, json!(604_800)),
        (429, json!(604_800)),
        (404, Value::Null),
    ] {
        let (_, answer) = fixture.read(&json!({"url": fixture.uri("/feed")})).await?;
        assert_eq!(answer["class"], "http_status", "{answer}");
        assert_eq!(answer["status"], status);
        assert_eq!(answer["retry_after_seconds"], expected);
    }
    assert_eq!(fixture.server.request_count(), 4);
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    Ok(())
}
