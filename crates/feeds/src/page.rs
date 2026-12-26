//! The feeds that a web page names in its `<link rel="alternate">` elements.

use extractor_document_ir::{ParseLimits, alternate_links};
use url::Url;

use crate::entries::{absolute, join};
use crate::{FeedFormat, FeedLink, MAX_LINKS, text};

/// Bytes of a page that are searched. The links are in its head.
const MAX_PAGE_BYTES: usize = 2 * 1_024 * 1_024;
/// Nodes of the part that is searched.
const MAX_PAGE_NODES: usize = 100_000;
/// Links to a feed that are looked at. A page can repeat one, or name addresses of no use.
const MAX_CANDIDATES: usize = 100;

/// Returns the feeds of a page in its order, each address once.
pub(crate) fn feeds(source: &str, address: &Url) -> Vec<FeedLink> {
    let (head, _) = source.split_at(source.floor_char_boundary(MAX_PAGE_BYTES));
    let limits = ParseLimits {
        max_input_bytes: MAX_PAGE_BYTES,
        max_dom_nodes: MAX_PAGE_NODES,
    };
    // A page over a limit names nothing.
    let Ok(alternates) = alternate_links(head, limits) else {
        return Vec::new();
    };
    let base = alternates
        .base
        .and_then(|base| join(base.trim(), address))
        .unwrap_or_else(|| address.clone());
    let mut feeds: Vec<FeedLink> = Vec::new();
    let candidates = alternates
        .links
        .into_iter()
        .filter_map(|link| format(&link.media_type).map(|format| (link, format)))
        .take(MAX_CANDIDATES);
    for (link, format) in candidates {
        let Some(url) = absolute(&link.href, &base) else {
            continue;
        };
        if feeds.len() < MAX_LINKS && feeds.iter().all(|feed| feed.url != url) {
            feeds.push(FeedLink {
                url,
                title: link.title.as_deref().and_then(text::title),
                format: Some(format),
            });
        }
    }
    feeds
}

fn format(media_type: &str) -> Option<FeedFormat> {
    let essence = media_type.split(';').next()?.trim().to_ascii_lowercase();
    match essence.as_str() {
        "application/rss+xml" | "text/rss+xml" | "application/x-rss+xml" => Some(FeedFormat::Rss),
        "application/atom+xml" => Some(FeedFormat::Atom),
        "application/rdf+xml" => Some(FeedFormat::Rdf),
        "application/feed+json" => Some(FeedFormat::Json),
        _ => None,
    }
}
