//! JSON Feed, versions 1 and 1.1.

use serde_json::Value;

use crate::FeedError;
use crate::entries::{MAX_RAW_ENTRIES, RawEntry, RawFeed, RawLink};

/// Every version is an address below this host.
const VERSION_HOST: &str = "jsonfeed.org/";

#[derive(serde::Deserialize)]
struct Document {
    version: String,
    title: Option<String>,
    home_page_url: Option<String>,
    #[serde(default)]
    items: Vec<Item>,
}

#[derive(serde::Deserialize)]
struct Item {
    /// A string by the specification, but numbers occur.
    id: Option<Value>,
    url: Option<String>,
    external_url: Option<String>,
    title: Option<String>,
    date_published: Option<String>,
    date_modified: Option<String>,
}

/// Reads `source`, which starts with a brace.
pub(crate) fn parse(source: &str) -> Result<RawFeed, FeedError> {
    let refused = if source.contains(VERSION_HOST) {
        FeedError::Malformed
    } else {
        FeedError::NotAFeed
    };
    let document: Document = serde_json::from_str(source).map_err(|_| refused)?;
    if !document.version.contains(VERSION_HOST) {
        return Err(FeedError::NotAFeed);
    }
    let link = |href| RawLink { href, base: None };
    let incomplete = document.items.len() > MAX_RAW_ENTRIES;
    let entries = document
        .items
        .into_iter()
        .take(MAX_RAW_ENTRIES)
        .map(|item| RawEntry {
            id: item.id.and_then(|id| match id {
                Value::String(id) => Some(id),
                Value::Number(id) => Some(id.to_string()),
                _ => None,
            }),
            id_is_link: true,
            link: item.url.or(item.external_url).map(link),
            title: item.title,
            published: item.date_published,
            updated: item.date_modified,
        })
        .collect();
    Ok(RawFeed {
        title: document.title,
        site: document.home_page_url.map(link),
        entries,
        incomplete,
    })
}
