//! RSS and Atom, read as a stream of events. No tree is built and no entity is expanded.

use std::sync::Arc;

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use url::Url;

use crate::entries::{MAX_RAW_ENTRIES, RawEntry, RawFeed, RawLink, join};
use crate::{FeedError, FeedFormat, MAX_DEPTH, MAX_REFRESH_SECONDS, MAX_URL_BYTES, text};

/// Bytes kept of one text field. The rest is not looked at.
const MAX_FIELD_BYTES: usize = 16 * 1_024;

/// Reads `source` as a feed. `None` means that its root element is not the one of a feed.
pub(crate) fn parse(
    source: &str,
    address: &Url,
) -> Result<Option<(RawFeed, FeedFormat)>, FeedError> {
    let mut reader = Reader::from_str(source);
    let config = reader.config_mut();
    config.allow_dangling_amp = true;
    config.allow_unmatched_ends = true;
    config.check_end_names = false;
    let mut scan: Option<Scan<'_>> = None;
    loop {
        let event = match reader.read_event() {
            Ok(Event::Eof) => {
                // The root element is still open, so entries can be missing.
                if let Some(scan) = &mut scan {
                    scan.raw.incomplete = true;
                }
                break;
            }
            Ok(event) => event,
            Err(_) => {
                // What was read before the damage is still good.
                if let Some(scan) = &mut scan {
                    scan.raw.incomplete = true;
                }
                break;
            }
        };
        if let Event::DocType(declaration) = &event
            && declares_entities(declaration.as_ref())
        {
            return Err(FeedError::Unsafe);
        }
        if let Some(scan) = &mut scan {
            scan.event(event)?;
            // Nothing after the root element belongs to the feed.
            if scan.raw.incomplete || scan.open.is_empty() {
                break;
            }
        } else if let Event::Start(root) | Event::Empty(root) = event {
            let Some(started) = Scan::start(&root, address) else {
                return Ok(None);
            };
            scan = Some(started);
        }
    }
    let Some(scan) = scan else {
        return Ok(None);
    };
    if scan.raw.entries.is_empty() && scan.raw.incomplete {
        return Err(FeedError::Malformed);
    }
    let mut raw = scan.raw;
    raw.refresh_seconds = scan.refresh.seconds();
    Ok(Some((raw, scan.format)))
}

fn declares_entities(declaration: &str) -> bool {
    const KEYWORD: &[u8] = b"<!ENTITY";
    declaration
        .as_bytes()
        .windows(KEYWORD.len())
        .any(|window| window.eq_ignore_ascii_case(KEYWORD))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Title,
    Link,
    Id,
    Published,
    Updated,
    /// Minutes, in RSS.
    TimeToLive,
    UpdatePeriod,
    UpdateFrequency,
}

/// What the feed says about its own changes.
#[derive(Default)]
struct Refresh {
    time_to_live: Option<u64>,
    period: Option<u64>,
    frequency: Option<u64>,
}

impl Refresh {
    fn store(&mut self, field: Field, text: &str) {
        let text = text.trim();
        let number = || text.parse().ok().filter(|number| *number > 0);
        match field {
            Field::TimeToLive => self.time_to_live = number(),
            Field::UpdateFrequency => self.frequency = number(),
            _ => {
                self.period = match text {
                    "hourly" => Some(3_600),
                    "daily" => Some(86_400),
                    // A longer period is above the limit of the answer anyway.
                    "weekly" | "monthly" | "yearly" => Some(MAX_REFRESH_SECONDS),
                    _ => None,
                };
            }
        }
    }

    /// The longest wait that the feed asks for.
    fn seconds(&self) -> Option<u64> {
        let live = self.time_to_live.map(|minutes| minutes.saturating_mul(60));
        let period = self
            .period
            .map(|period| period / self.frequency.unwrap_or(1));
        live.max(period)
            .filter(|seconds| *seconds > 0)
            .map(|seconds| seconds.min(MAX_REFRESH_SECONDS))
    }
}

/// How the text of a title is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Markup {
    Plain,
    Html,
}

/// An open element.
struct Open {
    name: String,
    /// Its `xml:base`, until a link needs it. Most elements hold no link, and to resolve each base
    /// would cost much time in a hostile document.
    declared_base: Option<String>,
    base: Option<Arc<Url>>,
}

impl Open {
    fn new(element: &BytesStart<'_>) -> Self {
        Self {
            name: element.name().as_ref().to_owned(),
            declared_base: declared_base(element),
            base: None,
        }
    }
}

/// The text of a field while its element is open.
struct Capture {
    field: Field,
    markup: Markup,
    /// Open elements without the one of the field.
    depth: usize,
    text: String,
}

struct Scan<'a> {
    address: &'a Url,
    format: FeedFormat,
    /// The prefix of the names of Atom in this document, with its colon.
    prefix: String,
    open: Vec<Open>,
    capture: Option<Capture>,
    /// The open entry, and the number of open elements that its fields have around them.
    entry: Option<(usize, RawEntry)>,
    /// The link that was found last names no page, so a page may still take its place.
    weak_link: bool,
    refresh: Refresh,
    raw: RawFeed,
}

impl<'a> Scan<'a> {
    fn start(root: &BytesStart<'_>, address: &'a Url) -> Option<Self> {
        let name = root.name();
        let (prefix, local) = split(name.as_ref());
        let format = if local.eq_ignore_ascii_case("rss") {
            FeedFormat::Rss
        } else if local == "feed" {
            FeedFormat::Atom
        } else if local == "RDF" {
            FeedFormat::Rdf
        } else {
            return None;
        };
        Some(Self {
            address,
            format,
            prefix: if format == FeedFormat::Atom {
                prefix.to_owned()
            } else {
                String::new()
            },
            open: vec![Open::new(root)],
            capture: None,
            entry: None,
            weak_link: false,
            refresh: Refresh::default(),
            raw: RawFeed::default(),
        })
    }

    fn event(&mut self, event: Event<'_>) -> Result<(), FeedError> {
        match event {
            Event::Start(element) => {
                if self.open.len() >= MAX_DEPTH {
                    return Err(FeedError::Unsafe);
                }
                self.element(&element);
                self.open.push(Open::new(&element));
            }
            Event::Empty(element) => {
                self.element(&element);
                self.close_down_to(self.open.len());
            }
            Event::End(element) => {
                // An end tag also ends what was left open inside its element. An end tag of
                // nothing is ignored.
                let name = element.name();
                if let Some(depth) = self
                    .open
                    .iter()
                    .rposition(|open| open.name == name.as_ref())
                {
                    self.open.truncate(depth);
                    self.close_down_to(depth);
                }
            }
            Event::Text(text) => self.text(text.as_ref()),
            Event::CData(text) => self.text(text.as_ref()),
            Event::GeneralRef(reference) => {
                let name = reference.as_ref();
                match text::reference(name) {
                    Some(value) => self.text(&value),
                    None => self.text(&format!("&{name};")),
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn text(&mut self, text: &str) {
        if let Some(capture) = &mut self.capture {
            let room = MAX_FIELD_BYTES.saturating_sub(capture.text.len());
            let (kept, _) = text.split_at(text.floor_char_boundary(room));
            capture.text.push_str(kept);
        }
    }

    /// Looks at an element before it counts as open.
    fn element(&mut self, element: &BytesStart<'_>) {
        if self.capture.is_some() {
            return;
        }
        let depth = self.open.len();
        let name = element.name();
        let (prefix, local) = split(name.as_ref());
        let local = local.to_ascii_lowercase();
        let own = prefix == self.prefix;
        if self.entry.is_none() && own && matches!(local.as_str(), "item" | "entry") {
            if self.raw.entries.len() >= MAX_RAW_ENTRIES {
                self.raw.incomplete = true;
                return;
            }
            let id = (self.format == FeedFormat::Rdf)
                .then(|| attribute(element, |name| split(name).1 == "about"))
                .flatten();
            let entry = RawEntry {
                id_is_link: id.is_some(),
                id,
                ..RawEntry::default()
            };
            self.entry = Some((depth + 1, entry));
            self.weak_link = false;
            return;
        }
        let in_entry = match &self.entry {
            // Deeper elements describe a part of the entry, such as the source of a copy.
            Some((fields, _)) if *fields != depth => return,
            Some(_) => true,
            None if self.in_channel() => false,
            None => return,
        };
        if local == "link"
            && let Some(href) = attribute(element, |name| name == "href")
        {
            self.link_element(element, &href, in_entry);
            return;
        }
        let Some(field) = field(prefix, &local, own) else {
            return;
        };
        if field == Field::Id
            && let Some((_, entry)) = &mut self.entry
        {
            // The guid of RSS is a link unless it says otherwise. The id of Atom only looks like
            // one, but an entry without a link has nothing better.
            entry.id_is_link = attribute(element, |name| name.eq_ignore_ascii_case("isPermaLink"))
                .is_none_or(|value| !value.trim().eq_ignore_ascii_case("false"));
        }
        let kind = attribute(element, |name| name == "type");
        let markup = match (self.format, kind.as_deref()) {
            (FeedFormat::Atom, Some("html" | "text/html")) => Markup::Html,
            (FeedFormat::Atom, _) => Markup::Plain,
            _ => Markup::Html,
        };
        self.capture = Some(Capture {
            field,
            markup,
            depth,
            text: String::new(),
        });
    }

    /// Whether the fields of the feed itself are here.
    fn in_channel(&self) -> bool {
        match self.format {
            FeedFormat::Atom => self.open.len() == 1,
            _ => self
                .open
                .last()
                .is_some_and(|open| open.name.eq_ignore_ascii_case("channel")),
        }
    }

    /// Reads a link in an attribute. RSS uses the element of Atom too.
    fn link_element(&mut self, element: &BytesStart<'_>, href: &str, in_entry: bool) {
        let relation = attribute(element, |name| name == "rel");
        if !matches!(
            relation.as_deref().map(str::trim),
            None | Some("" | "alternate")
        ) {
            return;
        }
        let html =
            attribute(element, |name| name == "type").is_none_or(|kind| kind.contains("html"));
        // The first page wins, and a page wins over another format.
        let first = match &self.entry {
            Some((_, entry)) if in_entry => entry.link.is_none(),
            _ => self.raw.site.is_none(),
        };
        let better = html && self.weak_link;
        if !(first || better) {
            return;
        }
        self.weak_link = first && !html;
        let outer = self.base();
        let own = declared_base(element)
            .and_then(|declared| join(&declared, outer.as_deref().unwrap_or(self.address)));
        let link = RawLink {
            href: href.to_owned(),
            base: own.map(Arc::new).or(outer),
        };
        match &mut self.entry {
            Some((_, entry)) if in_entry => entry.link = Some(link),
            _ => self.raw.site = Some(link),
        }
    }

    /// The base inside the open elements. `None` when the document declares none that is usable.
    fn base(&mut self) -> Option<Arc<Url>> {
        let mut base: Option<Arc<Url>> = None;
        for open in &mut self.open {
            if let Some(declared) = open.declared_base.take() {
                let outer = base.as_deref().unwrap_or(self.address);
                open.base = join(&declared, outer).map(Arc::new);
            }
            if open.base.is_some() {
                base.clone_from(&open.base);
            }
        }
        base
    }

    /// Ends the capture and the entry whose elements are closed.
    fn close_down_to(&mut self, depth: usize) {
        if self
            .capture
            .as_ref()
            .is_some_and(|open| open.depth >= depth)
            && let Some(capture) = self.capture.take()
        {
            self.store(capture);
        }
        if self
            .entry
            .as_ref()
            .is_some_and(|(fields, _)| *fields > depth)
            && let Some((_, entry)) = self.entry.take()
        {
            self.raw.entries.push(entry);
            self.weak_link = false;
        }
    }

    fn store(&mut self, capture: Capture) {
        let text = match (capture.field, capture.markup) {
            (Field::Title, Markup::Html) => text::from_html(&capture.text),
            _ => capture.text,
        };
        if text.trim().is_empty() {
            return;
        }
        if capture.field == Field::Link {
            let place = match &self.entry {
                Some((_, entry)) => &entry.link,
                None => &self.raw.site,
            };
            // The first value of a field wins.
            if place.is_none() {
                let link = Some(RawLink {
                    href: text,
                    base: self.base(),
                });
                match &mut self.entry {
                    Some((_, entry)) => entry.link = link,
                    None => self.raw.site = link,
                }
            }
            return;
        }
        let place = match (&mut self.entry, capture.field) {
            (Some((_, entry)), Field::Title) => &mut entry.title,
            (Some((_, entry)), Field::Id) => &mut entry.id,
            (Some((_, entry)), Field::Published) => &mut entry.published,
            (Some((_, entry)), Field::Updated) => &mut entry.updated,
            (None, Field::Title) => &mut self.raw.title,
            (None, field @ (Field::TimeToLive | Field::UpdatePeriod | Field::UpdateFrequency)) => {
                self.refresh.store(field, &text);
                return;
            }
            _ => return,
        };
        place.get_or_insert(text);
    }
}

/// The field that an element holds. `own` says that the name belongs to the format of the feed.
fn field(prefix: &str, local: &str, own: bool) -> Option<Field> {
    let dublin_core = matches!(prefix, "dc:" | "dcterms:");
    match local {
        "title" if own => Some(Field::Title),
        "link" if own => Some(Field::Link),
        "id" | "guid" if own => Some(Field::Id),
        "pubdate" | "published" | "issued" | "created" if own => Some(Field::Published),
        "updated" | "modified" if own => Some(Field::Updated),
        "date" | "issued" | "created" if dublin_core => Some(Field::Published),
        "modified" if dublin_core => Some(Field::Updated),
        "ttl" if own => Some(Field::TimeToLive),
        "updateperiod" if prefix == "sy:" => Some(Field::UpdatePeriod),
        "updatefrequency" if prefix == "sy:" => Some(Field::UpdateFrequency),
        "published" if prefix == "atom:" => Some(Field::Published),
        "updated" if prefix == "atom:" => Some(Field::Updated),
        _ => None,
    }
}

/// Splits a name into its prefix, with the colon, and the rest.
fn split(name: &str) -> (&str, &str) {
    let start = name.find(':').map_or(0, |colon| colon + 1);
    name.split_at(start)
}

/// The `xml:base` of an element. One that is too long for an address is dropped.
fn declared_base(element: &BytesStart<'_>) -> Option<String> {
    let declared = attribute(element, |name| name == "xml:base")?;
    let declared = declared.trim();
    (declared.len() <= MAX_URL_BYTES).then(|| declared.to_owned())
}

/// The decoded value of the first attribute that `wanted` accepts.
fn attribute(element: &BytesStart<'_>, wanted: impl Fn(&str) -> bool) -> Option<String> {
    element
        .attributes()
        .with_checks(false)
        .flatten()
        .find(|attribute| wanted(attribute.key.as_ref()))
        .map(|attribute| text::decode(&attribute.value))
}
