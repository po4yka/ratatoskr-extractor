//! Retrieval of a small body into memory, for a caller that keeps no artifact.

use bytes::{Bytes, BytesMut};
use extractor_url_routing::normalize;
use futures_util::StreamExt as _;
use url::Url;

use crate::body::open_body;
use crate::observations::record_success;
use crate::{SafeFetchError, SafeFetcher, response_header, within_total_deadline};

/// `ETag` and `Last-Modified` of an earlier answer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Validators {
    /// Strong or weak entity validator.
    pub etag: Option<String>,
    /// HTTP date validator.
    pub last_modified: Option<String>,
}

/// One retrieval that stores nothing.
#[derive(Debug, Clone)]
pub struct ReadRequest {
    /// Untrusted absolute HTTP(S) URL.
    pub url: String,
    /// Validators of the last read. Without one, the server is asked for the whole body.
    pub validators: Validators,
}

/// How one [`SafeFetcher::read`] ended.
#[derive(Debug, Clone)]
pub enum ReadOutcome {
    /// The server sent a body.
    Body(ReadBody),
    /// The validators of the request are still current.
    NotModified(Validators),
}

/// A complete decoded body with the facts that its parser needs.
#[derive(Debug, Clone)]
pub struct ReadBody {
    /// Decoded bytes.
    pub bytes: Bytes,
    /// Final URL after validated redirects.
    pub final_url: Url,
    /// `Content-Type` as the server declared it.
    pub content_type: Option<String>,
    /// Validators for the next read.
    pub validators: Validators,
}

impl Validators {
    pub(crate) const fn is_empty(&self) -> bool {
        self.etag.is_none() && self.last_modified.is_none()
    }

    fn of(headers: &reqwest::header::HeaderMap) -> Self {
        Self {
            etag: response_header(headers, reqwest::header::ETAG),
            last_modified: response_header(headers, reqwest::header::LAST_MODIFIED),
        }
    }
}

impl SafeFetcher {
    /// Returns a fetcher with a lower body limit. It shares the client, the concurrency limits and
    /// the pacing of this one.
    #[must_use]
    pub fn with_body_limit(&self, max_bytes: u64) -> Self {
        let mut fetcher = self.clone();
        fetcher.config.max_wire_bytes = fetcher.config.max_wire_bytes.min(max_bytes);
        fetcher.config.max_decoded_bytes = fetcher.config.max_decoded_bytes.min(max_bytes);
        fetcher
    }

    /// Whether the syntax, the scheme, the credentials or the port of `url` keep it from any request.
    /// The errors of a retrieval do not say if the URL of the request or a redirect was refused.
    #[must_use]
    pub fn refuses_url(&self, url: &str) -> bool {
        normalize(url, &self.routing_policy()).is_err()
    }

    /// Fetches one untrusted URL into memory and stores nothing.
    ///
    /// The network policy, the limits, the retries and the pacing are those of
    /// [`fetch`](Self::fetch).
    ///
    /// # Errors
    ///
    /// Returns [`SafeFetchError`] for URL, network, limit or cache failures.
    pub async fn read(&self, request: ReadRequest) -> Result<ReadOutcome, SafeFetchError> {
        Box::pin(self.read_inner(request, true)).await
    }

    pub(crate) async fn read_inner(
        &self,
        request: ReadRequest,
        enforce_literal_policy: bool,
    ) -> Result<ReadOutcome, SafeFetchError> {
        let exchange = self
            .exchange(&request.url, &request.validators, enforce_literal_policy)
            .await?;
        let answered = Validators::of(exchange.response.headers());
        if exchange.response.status() == reqwest::StatusCode::NOT_MODIFIED {
            if request.validators.is_empty() {
                return Err(SafeFetchError::CacheIntegrity);
            }
            return Ok(ReadOutcome::NotModified(Validators {
                etag: answered.etag.or(request.validators.etag),
                last_modified: answered.last_modified.or(request.validators.last_modified),
            }));
        }
        if !exchange.response.status().is_success() {
            return Err(SafeFetchError::RemoteStatus {
                status: exchange.response.status().as_u16(),
            });
        }
        let final_url = exchange.response.url().clone();
        let content_type =
            response_header(exchange.response.headers(), reqwest::header::CONTENT_TYPE);
        let started = exchange.context.started;
        let bytes = Box::pin(within_total_deadline(exchange.deadline, async {
            let mut body = open_body(exchange.response, &self.config).await?;
            let mut bytes = BytesMut::new();
            while let Some(chunk) = body.stream.next().await {
                match chunk {
                    Ok(chunk) => bytes.extend_from_slice(&chunk),
                    // The faults of the body say why it ended. Nothing else can end it.
                    Err(_) => return Err(body.faults.class().unwrap_or(SafeFetchError::Transport)),
                }
            }
            let length = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
            record_success("fresh", started.elapsed(), body.faults.wire_bytes(), length);
            Ok(bytes.freeze())
        }))
        .await?;
        Ok(ReadOutcome::Body(ReadBody {
            bytes,
            final_url,
            content_type,
            validators: answered,
        }))
    }
}

#[cfg(test)]
mod tests;
