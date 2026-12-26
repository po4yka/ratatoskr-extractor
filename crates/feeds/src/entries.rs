//! From the raw values of a document to the entries that a caller gets.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;

use extractor_url_routing::{RoutingPolicy, normalize};
use sha2::{Digest as _, Sha256};
use url::Url;

use crate::{Feed, FeedEntry, FeedFormat, MAX_ENTRIES, MAX_URL_BYTES, date, text};

/// Entries that are read from one document. Later ones are not looked at.
pub(crate) const MAX_RAW_ENTRIES: usize = 10_000;

/// What a document says, before any of it is judged.
#[derive(Debug, Default)]
pub(crate) struct RawFeed {
    pub(crate) title: Option<String>,
    pub(crate) site: Option<RawLink>,
    pub(crate) entries: Vec<RawEntry>,
    /// The document goes on after the last entry, but nothing more was read.
    pub(crate) incomplete: bool,
    pub(crate) refresh_seconds: Option<u64>,
}

/// One entry with the text of its fields. References are decoded, and titles hold no markup.
#[derive(Debug, Default)]
pub(crate) struct RawEntry {
    pub(crate) id: Option<String>,
    /// The id is an address of the entry.
    pub(crate) id_is_link: bool,
    pub(crate) link: Option<RawLink>,
    pub(crate) title: Option<String>,
    pub(crate) published: Option<String>,
    pub(crate) updated: Option<String>,
}

/// An address as it is written, with the base that the document declares for it.
#[derive(Debug, Clone)]
pub(crate) struct RawLink {
    pub(crate) href: String,
    pub(crate) base: Option<Arc<Url>>,
}

/// Resolves a reference. Nothing that is longer than an address may be has a use or a cost.
pub(crate) fn join(reference: &str, base: &Url) -> Option<Url> {
    if reference.len() > MAX_URL_BYTES {
        return None;
    }
    let resolved = base.join(reference).ok()?;
    (resolved.as_str().len() <= MAX_URL_BYTES).then_some(resolved)
}

/// Resolves an address of the document. `None` means that nobody could fetch it.
pub(crate) fn absolute(href: &str, base: &Url) -> Option<String> {
    let href = href.trim();
    if href.is_empty() {
        return None;
    }
    let resolved = join(href, base)?;
    normalized(resolved.as_str()).map(|_| resolved.into())
}

fn normalized(address: &str) -> Option<String> {
    normalize(address, &RoutingPolicy::default())
        .ok()
        .map(|url| url.normalized().as_str().to_owned())
}

/// Builds the answer. `address` is where the document came from.
pub(crate) fn finish(raw: RawFeed, format: FeedFormat, address: &Url) -> Feed {
    let site_url = raw
        .site
        .as_ref()
        .and_then(|link| absolute(&link.href, link.base.as_deref().unwrap_or(address)));
    // Atom resolves against the document. RSS has no rule, and its authors write addresses for the
    // site, which can have another host than the feed.
    let default_base = match (format, &site_url) {
        (FeedFormat::Rss | FeedFormat::Rdf, Some(site)) => Url::parse(site).ok(),
        _ => None,
    }
    .unwrap_or_else(|| address.clone());

    let mut truncated = raw.incomplete;
    let mut skipped = 0;
    let mut linked = Vec::with_capacity(raw.entries.len());
    for entry in raw.entries {
        match entry_url(&entry, &default_base) {
            Some(url) => linked.push((entry, url)),
            None => skipped += 1,
        }
    }
    let ids = identities(&linked);
    let mut seen = HashSet::new();
    let mut entries = Vec::with_capacity(linked.len());
    for ((entry, url), id) in linked.into_iter().zip(ids) {
        if seen.insert(id.clone()) {
            entries.push(FeedEntry {
                id,
                url,
                title: entry.title.as_deref().and_then(text::title),
                published_at: entry.published.as_deref().and_then(date::to_utc),
                updated_at: entry.updated.as_deref().and_then(date::to_utc),
            });
        }
    }
    if entries.len() > MAX_ENTRIES {
        truncated = true;
        entries = newest(entries);
    }
    Feed {
        format,
        title: raw.title.as_deref().and_then(text::title),
        site_url,
        entries,
        truncated,
        skipped,
        refresh_hint_seconds: raw.refresh_seconds,
    }
}

fn entry_url(entry: &RawEntry, default_base: &Url) -> Option<String> {
    let link = entry
        .link
        .as_ref()
        .and_then(|link| absolute(&link.href, link.base.as_deref().unwrap_or(default_base)));
    link.or_else(|| {
        // Only an absolute address: a relative one would be a guess.
        let id = entry.id.as_deref().filter(|_| entry.id_is_link)?;
        absolute(Url::parse(id.trim()).ok()?.as_str(), default_base)
    })
}

/// Gives each entry its identity. The parts that authors edit, such as the title, have no share.
fn identities(entries: &[(RawEntry, String)]) -> Vec<String> {
    // Some generators write one id into every entry. The link then parts them.
    let mut links_of_id: HashMap<&str, HashSet<&str>> = HashMap::new();
    for (entry, url) in entries {
        if let Some(id) = own_id(entry) {
            links_of_id.entry(id).or_default().insert(url);
        }
    }
    entries
        .iter()
        .map(|(entry, url)| {
            let link = normalized(url).unwrap_or_else(|| url.clone());
            match own_id(entry) {
                Some(id) if links_of_id.get(id).is_some_and(|links| links.len() > 1) => {
                    digest(&["id-and-link", id, &link])
                }
                Some(id) => digest(&["id", id]),
                None => digest(&["link", &link]),
            }
        })
        .collect()
}

fn own_id(entry: &RawEntry) -> Option<&str> {
    entry
        .id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
}

fn digest(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"ratatoskr.feed-entry");
    for part in parts {
        hasher.update(b"\0");
        hasher.update(part.as_bytes());
    }
    let mut hex = String::with_capacity(64);
    for byte in hasher.finalize() {
        // Writing to a string cannot fail.
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Keeps the newest entries in the order of the document, or its first ones when a date is missing.
fn newest(mut entries: Vec<FeedEntry>) -> Vec<FeedEntry> {
    let date = |entry: &FeedEntry| {
        entry
            .published_at
            .clone()
            .or_else(|| entry.updated_at.clone())
    };
    // The format of the dates sorts as text.
    let dates = entries.iter().map(date).collect::<Option<Vec<_>>>();
    if let Some(dates) = dates {
        let mut order = (0..entries.len()).collect::<Vec<_>>();
        order.sort_by(|left, right| dates.get(*right).cmp(&dates.get(*left)));
        let kept = order.into_iter().take(MAX_ENTRIES).collect::<HashSet<_>>();
        let mut index = 0;
        entries.retain(|_| {
            index += 1;
            kept.contains(&(index - 1))
        });
    } else {
        entries.truncate(MAX_ENTRIES);
    }
    entries
}
