//! The bounded response body: wire and decoded bytes are counted while they stream.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use extractor_core::FetchConfig;
use futures_util::{Stream, StreamExt as _};
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio_util::io::StreamReader;

use crate::SafeFetchError;

/// The decoded chunks of one body.
pub(super) type BodyStream = Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>;

/// A response body whose first bytes were read.
pub(super) struct OpenBody {
    /// The first decoded bytes, for a look at the format. The stream holds them too.
    pub(super) prefix: Bytes,
    /// The whole decoded body. An error in it has its class in `faults`.
    pub(super) stream: BodyStream,
    /// Why the stream ended with an error.
    pub(super) faults: BodyFaults,
}

/// What stopped a body stream. The stream itself can carry only an I/O error.
#[derive(Debug, Clone, Default)]
pub(super) struct BodyFaults(Arc<Observed>);

#[derive(Debug, Default)]
struct Observed {
    wire_bytes: AtomicU64,
    wire_limit: AtomicBool,
    decoded_limit: AtomicBool,
    malformed: AtomicBool,
    idle: AtomicBool,
}

impl BodyFaults {
    // Ordering of every access: the counter and the flags have no synchronization role. They are
    // read after the stream ended or returned its error, by the task that polled it.
    pub(super) fn wire_bytes(&self) -> u64 {
        self.0.wire_bytes.load(Ordering::Relaxed)
    }

    pub(super) fn class(&self) -> Option<SafeFetchError> {
        [
            (&self.0.wire_limit, SafeFetchError::WireBodyTooLarge),
            (&self.0.decoded_limit, SafeFetchError::DecodedBodyTooLarge),
            (&self.0.malformed, SafeFetchError::MalformedEncoding),
            (&self.0.idle, SafeFetchError::TimeoutReadIdle),
        ]
        .into_iter()
        .find_map(|(flag, class)| flag.load(Ordering::Relaxed).then_some(class))
    }
}

#[derive(Debug, Clone, Copy)]
enum Encoding {
    Identity,
    Gzip,
    Brotli,
    Zstd,
}

#[derive(Debug, Clone, Copy)]
enum ReadFailure {
    Idle,
    Malformed,
}

/// Checks the declared length and the encoding, and reads the first decoded bytes.
pub(super) async fn open_body(
    response: reqwest::Response,
    config: &FetchConfig,
) -> Result<OpenBody, SafeFetchError> {
    if response
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|length| length > config.max_wire_bytes)
    {
        return Err(SafeFetchError::DeclaredBodyTooLarge);
    }
    let encoding = content_encoding(response.headers())?;
    let faults = BodyFaults::default();
    let wire = wire_stream(response, faults.clone(), config.max_wire_bytes);
    let mut reader = decoder(encoding, StreamReader::new(wire));
    let idle_timeout = Duration::from_millis(config.read_idle_timeout_ms);
    let prefix_capacity = usize::try_from(config.max_decoded_bytes.min(511) + 1)
        .map_err(|_| SafeFetchError::DecodedBodyTooLarge)?;
    let mut prefix = vec![0_u8; prefix_capacity];
    let first_read = read_decoded(reader.as_mut(), &mut prefix, idle_timeout).await;
    if faults.0.wire_limit.load(Ordering::Relaxed) {
        return Err(SafeFetchError::WireBodyTooLarge);
    }
    let first_read = first_read.map_err(|kind| match kind {
        ReadFailure::Idle => SafeFetchError::TimeoutReadIdle,
        ReadFailure::Malformed => SafeFetchError::MalformedEncoding,
    })?;
    prefix.truncate(first_read);
    let prefix = Bytes::from(prefix);
    let decoded = u64::try_from(first_read).map_err(|_| SafeFetchError::DecodedBodyTooLarge)?;
    if decoded > config.max_decoded_bytes {
        return Err(SafeFetchError::DecodedBodyTooLarge);
    }
    let rest = decoded_stream(
        reader,
        faults.clone(),
        decoded,
        config.max_decoded_bytes,
        idle_timeout,
    );
    let first = prefix.clone();
    Ok(OpenBody {
        prefix,
        stream: Box::pin(futures_util::stream::once(async move { Ok(first) }).chain(rest)),
        faults,
    })
}

fn wire_stream(
    response: reqwest::Response,
    faults: BodyFaults,
    max_bytes: u64,
) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Send {
    response.bytes_stream().map(move |result| {
        let chunk = result.map_err(|_| std::io::Error::other("response body stream failed"))?;
        let length = u64::try_from(chunk.len())
            .map_err(|_| std::io::Error::other("response chunk length overflow"))?;
        let previous = faults.0.wire_bytes.fetch_add(length, Ordering::Relaxed);
        if previous
            .checked_add(length)
            .is_none_or(|total| total > max_bytes)
        {
            faults.0.wire_limit.store(true, Ordering::Relaxed);
            Err(std::io::Error::other("wire byte limit exceeded"))
        } else {
            Ok(chunk)
        }
    })
}

fn decoded_stream(
    reader: Pin<Box<dyn AsyncRead + Send>>,
    faults: BodyFaults,
    already_decoded: u64,
    max_bytes: u64,
    idle_timeout: Duration,
) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Send {
    futures_util::stream::unfold((reader, already_decoded), move |(mut reader, decoded)| {
        let faults = faults.clone();
        async move {
            let mut buffer = vec![0_u8; 8_192];
            let (flag, reason) =
                match read_decoded(reader.as_mut(), &mut buffer, idle_timeout).await {
                    Ok(0) => return None,
                    Ok(read) => {
                        let next = u64::try_from(read)
                            .ok()
                            .and_then(|read| decoded.checked_add(read))
                            .filter(|next| *next <= max_bytes);
                        if let Some(next) = next {
                            buffer.truncate(read);
                            return Some((Ok(Bytes::from(buffer)), (reader, next)));
                        }
                        (&faults.0.decoded_limit, "decoded limit")
                    }
                    Err(ReadFailure::Idle) => (&faults.0.idle, "body idle timeout"),
                    Err(ReadFailure::Malformed) => (&faults.0.malformed, "malformed encoding"),
                };
            flag.store(true, Ordering::Relaxed);
            Some((Err(std::io::Error::other(reason)), (reader, decoded)))
        }
    })
}

fn content_encoding(headers: &reqwest::header::HeaderMap) -> Result<Encoding, SafeFetchError> {
    match headers
        .get(reqwest::header::CONTENT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("" | "identity") => Ok(Encoding::Identity),
        Some("gzip") => Ok(Encoding::Gzip),
        Some("br") => Ok(Encoding::Brotli),
        Some("zstd") => Ok(Encoding::Zstd),
        Some(_) => Err(SafeFetchError::UnsupportedEncoding),
    }
}

fn decoder<R>(encoding: Encoding, reader: R) -> std::pin::Pin<Box<dyn AsyncRead + Send>>
where
    R: tokio::io::AsyncBufRead + Send + 'static,
{
    match encoding {
        Encoding::Identity => Box::pin(reader),
        Encoding::Gzip => Box::pin(async_compression::tokio::bufread::GzipDecoder::new(reader)),
        Encoding::Brotli => Box::pin(async_compression::tokio::bufread::BrotliDecoder::new(
            reader,
        )),
        Encoding::Zstd => Box::pin(async_compression::tokio::bufread::ZstdDecoder::new(reader)),
    }
}

async fn read_decoded(
    mut reader: std::pin::Pin<&mut (dyn AsyncRead + Send)>,
    buffer: &mut [u8],
    idle_timeout: Duration,
) -> Result<usize, ReadFailure> {
    match tokio::time::timeout(idle_timeout, reader.read(buffer)).await {
        Ok(Ok(read)) => Ok(read),
        Ok(Err(_)) => Err(ReadFailure::Malformed),
        Err(_) => Err(ReadFailure::Idle),
    }
}
