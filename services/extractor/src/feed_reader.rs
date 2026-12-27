//! The internal route that reads one feed for Platform.
//!
//! Platform owns the subscriptions and may not reach the internet, and this service owns safe
//! retrieval. The route keeps nothing and returns only what the parser understood, never the bytes.

use std::sync::Arc;
use std::time::Instant;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use axum::routing::post;
use extractor_feeds::{
    FeedDocument, FeedEntry, FeedError, FeedFormat, FeedLink, MAX_REFRESH_SECONDS,
};
use extractor_safe_fetch::{ReadOutcome, ReadRequest, SafeFetchError, SafeFetcher, Validators};
use secrecy::{ExposeSecret as _, SecretString};
use sha2::{Digest as _, Sha256};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::AdmissionController;

/// The path of the route.
pub const FEED_READ_ROUTE: &str = "/internal/feeds/read";
/// Bytes of a request body.
const MAX_REQUEST_BYTES: usize = 16 * 1_024;
/// Bytes of a feed, on the wire and decoded.
const MAX_FEED_BYTES: u64 = 8 * 1_024 * 1_024;
/// Bytes of an `ETag` or a `Last-Modified`.
const MAX_VALIDATOR_BYTES: usize = 1_024;
/// The longest wait that `Retry-After` can ask the caller for: 7 days.
const MAX_RETRY_AFTER_SECONDS: u64 = 604_800;
/// Reads in progress. Each can hold a whole feed in memory twice.
const MAX_PARALLEL_READS: usize = 4;

#[derive(Clone)]
struct FeedReader {
    fetcher: SafeFetcher,
    admission: AdmissionController,
    secret: Arc<SecretString>,
    reads: Arc<Semaphore>,
}

/// Builds the router of the listener for other services.
///
/// `fetcher` shares its pacing and its concurrency limits with the captures.
pub fn feed_reader_router(
    fetcher: &SafeFetcher,
    admission: AdmissionController,
    secret: Arc<SecretString>,
) -> Router {
    let state = FeedReader {
        fetcher: fetcher.with_body_limit(MAX_FEED_BYTES),
        admission,
        secret,
        reads: Arc::new(Semaphore::new(MAX_PARALLEL_READS)),
    };
    Router::new()
        .route(FEED_READ_ROUTE, post(read_feed))
        .with_state(state)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FeedRead {
    url: String,
    etag: Option<String>,
    last_modified: Option<String>,
}

/// How a read ended. The names are the interface of the route.
#[derive(serde::Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum Answer {
    Feed {
        feed: FeedHead,
        validators: SentValidators,
        entries: Vec<FeedEntry>,
        truncated: bool,
        skipped: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        refresh_hint_seconds: Option<u64>,
    },
    NotModified {
        validators: SentValidators,
        #[serde(skip_serializing_if = "Option::is_none")]
        refresh_hint_seconds: Option<u64>,
    },
    FeedsFound {
        feeds: Vec<FeedLink>,
    },
    Failed(Failure),
}

#[derive(serde::Serialize)]
struct FeedHead {
    url: String,
    format: FeedFormat,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    site_url: Option<String>,
    moved_permanently: bool,
}

#[derive(serde::Serialize)]
struct SentValidators {
    #[serde(skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_modified: Option<String>,
}

#[derive(serde::Serialize)]
struct Failure {
    class: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_after_seconds: Option<u64>,
}

/// The call itself was refused, before or without a read.
#[derive(Debug, Clone, Copy)]
enum Refusal {
    Unauthorized,
    /// An authorized caller sent no body. It asks only whether the route is there.
    Probe,
    InvalidRequest,
    TooLarge,
    Busy,
}

impl Refusal {
    const fn parts(self) -> (StatusCode, &'static str) {
        match self {
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized"),
            Self::Probe | Self::InvalidRequest => (StatusCode::BAD_REQUEST, "invalid_request"),
            Self::TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "request_too_large"),
            Self::Busy => (StatusCode::SERVICE_UNAVAILABLE, "busy"),
        }
    }
}

impl Answer {
    const fn failed(class: &'static str) -> Self {
        Self::Failed(Failure {
            class,
            status: None,
            retry_after_seconds: None,
        })
    }

    /// A bounded name for the metric and the log.
    const fn outcome(&self) -> &'static str {
        match self {
            Self::Feed { .. } => "feed",
            Self::NotModified { .. } => "not_modified",
            Self::FeedsFound { .. } => "feeds_found",
            Self::Failed(failure) => failure.class,
        }
    }
}

impl From<Validators> for SentValidators {
    fn from(validators: Validators) -> Self {
        // The caller stores them, so a server cannot make them long.
        let bounded = |value: Option<String>| value.filter(|v| v.len() <= MAX_VALIDATOR_BYTES);
        Self {
            etag: bounded(validators.etag),
            last_modified: bounded(validators.last_modified),
        }
    }
}

async fn read_feed(State(reader): State<FeedReader>, request: Request) -> Response {
    let started = Instant::now();
    let answer = reader.answer(request).await;
    let outcome = match &answer {
        Ok(answer) => Some(answer.outcome()),
        Err(Refusal::Probe) => None,
        Err(refusal) => Some(refusal.parts().1),
    };
    if let Some(outcome) = outcome {
        metrics::counter!("ratatoskr_extractor_feed_reads_total", "outcome" => outcome)
            .increment(1);
        // No address: the feeds that a person follows are private.
        tracing::info!(
            outcome,
            duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "feed_read"
        );
    }
    match answer {
        Ok(answer) => json(StatusCode::OK, &answer),
        Err(refusal) => {
            let (status, error) = refusal.parts();
            json(status, &serde_json::json!({ "error": error }))
        }
    }
}

impl FeedReader {
    async fn answer(&self, request: Request) -> Result<Answer, Refusal> {
        if !authorized(&request, &self.secret) {
            return Err(Refusal::Unauthorized);
        }
        let body = axum::body::to_bytes(request.into_body(), MAX_REQUEST_BYTES)
            .await
            .map_err(|_| Refusal::TooLarge)?;
        if body.is_empty() {
            return Err(Refusal::Probe);
        }
        let request: FeedRead =
            serde_json::from_slice(&body).map_err(|_| Refusal::InvalidRequest)?;
        for validator in [&request.etag, &request.last_modified]
            .into_iter()
            .flatten()
        {
            if validator.len() > MAX_VALIDATOR_BYTES || HeaderValue::from_str(validator).is_err() {
                return Err(Refusal::InvalidRequest);
            }
        }
        if self.fetcher.refuses_url(&request.url) {
            return Ok(Answer::failed("url_invalid"));
        }
        let permit = self.admission.try_admit().map_err(|_| Refusal::Busy)?;
        let read = Arc::clone(&self.reads)
            .try_acquire_owned()
            .map_err(|_| Refusal::Busy)?;
        let stop = permit.cancellation_token();
        tokio::select! {
            () = stop.cancelled() => Err(Refusal::Busy),
            answer = self.read(request, read) => answer,
        }
    }

    async fn read(&self, request: FeedRead, read: OwnedSemaphorePermit) -> Result<Answer, Refusal> {
        let outcome = self
            .fetcher
            .read(ReadRequest {
                url: request.url,
                validators: Validators {
                    etag: request.etag,
                    last_modified: request.last_modified,
                },
            })
            .await;
        let body = match outcome {
            Ok(ReadOutcome::Body(body)) => body,
            Ok(ReadOutcome::NotModified {
                validators,
                max_age,
            }) => {
                return Ok(Answer::NotModified {
                    validators: validators.into(),
                    refresh_hint_seconds: refresh_hint(max_age, None),
                });
            }
            Ok(ReadOutcome::Refused {
                status,
                retry_after,
            }) => {
                return Ok(Answer::Failed(Failure {
                    class: "http_status",
                    status: Some(status),
                    retry_after_seconds: retry_after.map(|wait| wait.min(MAX_RETRY_AFTER_SECONDS)),
                }));
            }
            Err(SafeFetchError::Overloaded) => return Err(Refusal::Busy),
            Err(error) => return Ok(fetch_failure(&error)),
        };
        let url = body.final_url.to_string();
        let validators = body.validators.into();
        let (max_age, moved_permanently) = (body.max_age, body.moved_permanently);
        // A caller that went away does not stop the parser, so the parser holds the permit.
        let parsed = tokio::task::spawn_blocking(move || {
            let _read = read;
            extractor_feeds::parse(&body.bytes, body.content_type.as_deref(), &body.final_url)
        })
        .await;
        Ok(match parsed {
            Ok(Ok(FeedDocument::Feed(feed))) => Answer::Feed {
                feed: FeedHead {
                    url,
                    format: feed.format,
                    title: feed.title,
                    site_url: feed.site_url,
                    moved_permanently,
                },
                validators,
                entries: feed.entries,
                truncated: feed.truncated,
                skipped: feed.skipped,
                refresh_hint_seconds: refresh_hint(max_age, feed.refresh_hint_seconds),
            },
            Ok(Ok(FeedDocument::Links(feeds))) => Answer::FeedsFound { feeds },
            Ok(Err(FeedError::NotAFeed)) => Answer::failed("not_a_feed"),
            Ok(Err(FeedError::Unsafe)) => Answer::failed("unsafe_document"),
            // A parser that panicked on a document could not read it.
            Ok(Err(FeedError::Malformed)) | Err(_) => Answer::failed("malformed"),
        })
    }
}

/// Whether the caller sent the secret of the listener.
pub(crate) fn authorized(request: &Request, secret: &SecretString) -> bool {
    let sent = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.as_bytes().strip_prefix(b"Bearer "))
        .unwrap_or_default();
    // Digests have one length and tell nothing about the secret, so their comparison may stop
    // at the first difference.
    Sha256::digest(sent) == Sha256::digest(secret.expose_secret().as_bytes())
}

/// The longer of the waits that the headers and the document ask for. None is no wish.
fn refresh_hint(max_age: Option<u64>, of_feed: Option<u64>) -> Option<u64> {
    max_age
        .max(of_feed)
        .filter(|seconds| *seconds > 0)
        .map(|seconds| seconds.min(MAX_REFRESH_SECONDS))
}

fn fetch_failure(error: &SafeFetchError) -> Answer {
    Answer::failed(match error {
        SafeFetchError::AddressPolicy => "address_denied",
        SafeFetchError::Dns => "dns",
        SafeFetchError::TimeoutTotal
        | SafeFetchError::TimeoutFirstByte
        | SafeFetchError::TimeoutReadIdle => "timeout",
        // The URL of the request was accepted, so a refused one is the target of a redirect.
        SafeFetchError::Url(_)
        | SafeFetchError::RedirectLocation
        | SafeFetchError::RedirectLoop
        | SafeFetchError::RedirectLimit => "redirect",
        SafeFetchError::DeclaredBodyTooLarge
        | SafeFetchError::WireBodyTooLarge
        | SafeFetchError::DecodedBodyTooLarge => "too_large",
        SafeFetchError::UnsupportedEncoding | SafeFetchError::MalformedEncoding => "malformed",
        _ => "transport",
    })
}

pub(crate) fn json(status: StatusCode, value: &impl serde::Serialize) -> Response {
    // These values have only text keys, so they always serialize.
    let body = serde_json::to_vec(value).unwrap_or_default();
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}
