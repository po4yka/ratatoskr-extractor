#![forbid(unsafe_code)]

//! Bounded parsing of untrusted feeds: RSS 2.0, Atom, RSS 1.0 and JSON Feed.
//!
//! The bytes come from the network, and real feeds are often broken. The parser repairs what has
//! one sensible reading, refuses what is dangerous, and never fetches anything.

mod date;
mod entries;
mod json;
mod page;
mod text;
mod xml;

use extractor_document_ir::{declared_charset, decode_xml};
use url::Url;

/// Entries that one read returns at most.
pub const MAX_ENTRIES: usize = 200;
/// Feeds of one web page that one read names at most.
pub const MAX_LINKS: usize = 10;
/// Characters of a title.
pub const MAX_TITLE_CHARS: usize = 300;
/// Bytes of an address.
pub const MAX_URL_BYTES: usize = 2_048;
/// Seconds between two reads that a feed can ask for: 7 days.
pub const MAX_REFRESH_SECONDS: u64 = 604_800;
/// Open elements of an XML document.
pub const MAX_DEPTH: usize = 256;

/// The format that a feed was read as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedFormat {
    /// RSS 0.9x and 2.0.
    Rss,
    /// Atom.
    Atom,
    /// RSS 0.90 and 1.0, which are RDF.
    Rdf,
    /// JSON Feed.
    Json,
}

/// One entry of a feed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct FeedEntry {
    /// 64 hexadecimal characters, the same in every read of the feed.
    pub id: String,
    /// Absolute HTTP(S) address.
    pub url: String,
    /// Plain text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// RFC 3339 in UTC.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    /// RFC 3339 in UTC.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

/// A parsed feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Feed {
    /// The format of the document.
    pub format: FeedFormat,
    /// Plain text.
    pub title: Option<String>,
    /// Absolute HTTP(S) address of the site.
    pub site_url: Option<String>,
    /// Entries in the order of the document, at most [`MAX_ENTRIES`].
    pub entries: Vec<FeedEntry>,
    /// Whether the document has more entries than `entries` and `skipped` together.
    pub truncated: bool,
    /// Entries left out because they have no usable link.
    pub skipped: usize,
    /// Seconds that the feed asks its readers to wait, from 1 to [`MAX_REFRESH_SECONDS`].
    pub refresh_hint_seconds: Option<u64>,
}

/// A feed that a web page names.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct FeedLink {
    /// Absolute HTTP(S) address.
    pub url: String,
    /// Plain text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The format that the page declares.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<FeedFormat>,
}

/// What a document turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedDocument {
    /// A feed.
    Feed(Feed),
    /// A web page that names at least one feed, at most [`MAX_LINKS`].
    Links(Vec<FeedLink>),
}

/// Why a document gave neither entries nor feeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FeedError {
    /// It is no feed and names none.
    #[error("the document is not a feed")]
    NotAFeed,
    /// It starts as a feed and cannot be read.
    #[error("the feed is malformed")]
    Malformed,
    /// It declares entities or nests too deep.
    #[error("the feed uses a construct that is refused")]
    Unsafe,
}

/// Reads one document that was fetched from `address`.
///
/// `content_type` is the declared `Content-Type`; only its `charset` counts.
///
/// # Errors
///
/// Returns [`FeedError`] when the document is no feed and names none, or when it is refused.
pub fn parse(
    bytes: &[u8],
    content_type: Option<&str>,
    address: &Url,
) -> Result<FeedDocument, FeedError> {
    let source = decode_xml(bytes, content_type.and_then(declared_charset));
    // Some generators write a mark or empty lines before the document.
    let source = source.trim_start_matches(|ch: char| ch.is_whitespace() || ch == '\u{FEFF}');
    if source.starts_with('{') {
        let raw = json::parse(source)?;
        return Ok(FeedDocument::Feed(entries::finish(
            raw,
            FeedFormat::Json,
            address,
        )));
    }
    if let Some((raw, format)) = xml::parse(source, address)? {
        return Ok(FeedDocument::Feed(entries::finish(raw, format, address)));
    }
    let links = page::feeds(source, address);
    if links.is_empty() {
        Err(FeedError::NotAFeed)
    } else {
        Ok(FeedDocument::Links(links))
    }
}
