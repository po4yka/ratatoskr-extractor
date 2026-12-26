//! RSS and Atom, read as a stream of events. No tree is built and no entity is expanded.

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use url::Url;

use crate::entries::{MAX_RAW_ENTRIES, RawEntry, RawFeed, RawLink};
use crate::{FeedError, FeedFormat, MAX_DEPTH, text};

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
            Ok(Event::Eof) => break,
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
            if scan.raw.incomplete {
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
    if scan.raw.entries.is_empty() && (scan.raw.incomplete || !scan.open.is_empty()) {
        return Err(FeedError::Malformed);
    }
    Ok(Some((scan.raw, scan.format)))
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
    base: Option<Url>,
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
        let mut scan = Self {
            address,
            format,
            prefix: if format == FeedFormat::Atom {
                prefix.to_owned()
            } else {
                String::new()
            },
            open: Vec::new(),
            capture: None,
            entry: None,
            weak_link: false,
            raw: RawFeed::default(),
        };
        let base = scan.base(root);
        scan.open.push(Open {
            name: name.as_ref().to_owned(),
            base,
        });
        Some(scan)
    }

    fn event(&mut self, event: Event<'_>) -> Result<(), FeedError> {
        match event {
            Event::Start(element) => {
                if self.open.len() >= MAX_DEPTH {
                    return Err(FeedError::Unsafe);
                }
                self.element(&element);
                let base = self.base(&element);
                self.open.push(Open {
                    name: element.name().as_ref().to_owned(),
                    base,
                });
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
        let link = RawLink {
            href: href.to_owned(),
            base: self.base(element),
        };
        let place = match &mut self.entry {
            Some((_, entry)) if in_entry => &mut entry.link,
            _ => &mut self.raw.site,
        };
        // The first page wins, and a page wins over another format.
        if place.is_none() {
            *place = Some(link);
            if !html {
                self.weak_link = true;
            }
        } else if html && self.weak_link {
            *place = Some(link);
            self.weak_link = false;
        }
    }

    /// The declared base of an element. `None` when the document declares none around it.
    fn base(&self, element: &BytesStart<'_>) -> Option<Url> {
        let outer = self.open.last().and_then(|open| open.base.as_ref());
        match attribute(element, |name| name == "xml:base") {
            Some(declared) => outer
                .unwrap_or(self.address)
                .join(declared.trim())
                .ok()
                .or_else(|| outer.cloned()),
            None => outer.cloned(),
        }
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
        let link = |href| RawLink {
            href,
            base: self.open.last().and_then(|open| open.base.clone()),
        };
        // The first value of a field wins.
        let place = match (&mut self.entry, capture.field) {
            (Some((_, entry)), Field::Link) => {
                entry.link.get_or_insert(link(text));
                return;
            }
            (None, Field::Link) => {
                self.raw.site.get_or_insert(link(text));
                return;
            }
            (Some((_, entry)), Field::Title) => &mut entry.title,
            (Some((_, entry)), Field::Id) => &mut entry.id,
            (Some((_, entry)), Field::Published) => &mut entry.published,
            (Some((_, entry)), Field::Updated) => &mut entry.updated,
            (None, Field::Title) => &mut self.raw.title,
            (None, _) => return,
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

/// The decoded value of the first attribute that `wanted` accepts.
fn attribute(element: &BytesStart<'_>, wanted: impl Fn(&str) -> bool) -> Option<String> {
    element
        .attributes()
        .with_checks(false)
        .flatten()
        .find(|attribute| wanted(attribute.key.as_ref()))
        .map(|attribute| text::decode(&attribute.value))
}
