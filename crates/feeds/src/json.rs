//! JSON Feed, versions 1 and 1.1.
//!
//! A value of a wrong type counts as absent, and nothing is kept that the answer does not need: a
//! tree of the document would take many times its size.

use std::fmt;

use serde::de::{Deserialize, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use crate::FeedError;
use crate::entries::{MAX_RAW_ENTRIES, RawEntry, RawFeed, RawLink};

/// Every version is an address below this host.
const VERSION_HOST: &str = "jsonfeed.org/";

/// The fields of an item that are read.
const FIELDS: [&str; 6] = [
    "id",
    "url",
    "external_url",
    "title",
    "date_published",
    "date_modified",
];

#[derive(serde::Deserialize)]
struct Document {
    version: Value,
    #[serde(default)]
    title: Value,
    #[serde(default)]
    home_page_url: Value,
    #[serde(default)]
    items: Items,
}

/// A value that is read, or left out for its type.
#[derive(Default)]
enum Value {
    Text(String),
    Number(String),
    #[default]
    Other,
}

impl Value {
    fn text(self) -> Option<String> {
        match self {
            Self::Text(text) => Some(text),
            _ => None,
        }
    }

    /// A string by the specification, but numbers occur.
    fn id(self) -> Option<String> {
        match self {
            Self::Text(id) | Self::Number(id) => Some(id),
            Self::Other => None,
        }
    }
}

#[derive(Default)]
struct Items {
    entries: Vec<RawEntry>,
    incomplete: bool,
}

/// One item. What is no object has no link, so it is counted as an entry without one.
struct Item(RawEntry);

/// Implements the methods for the values that a visitor leaves out.
macro_rules! leave_out {
    ($value:expr; $($method:ident: $kind:ty),*) => {
        $(fn $method<E>(self, _: $kind) -> Result<Self::Value, E> { Ok($value) })*
        fn visit_unit<E>(self) -> Result<Self::Value, E> { Ok($value) }
    };
}

fn drain_sequence<'de, A: SeqAccess<'de>>(mut sequence: A) -> Result<(), A::Error> {
    while sequence.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(AnyValue)
    }
}

struct AnyValue;

impl<'de> Visitor<'de> for AnyValue {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a value")
    }

    leave_out!(Value::Other; visit_bool: bool);

    fn visit_str<E>(self, text: &str) -> Result<Value, E> {
        Ok(Value::Text(text.to_owned()))
    }

    fn visit_string<E>(self, text: String) -> Result<Value, E> {
        Ok(Value::Text(text))
    }

    fn visit_u64<E>(self, number: u64) -> Result<Value, E> {
        Ok(Value::Number(number.to_string()))
    }

    fn visit_i64<E>(self, number: i64) -> Result<Value, E> {
        Ok(Value::Number(number.to_string()))
    }

    fn visit_f64<E>(self, number: f64) -> Result<Value, E> {
        Ok(Value::Number(number.to_string()))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, sequence: A) -> Result<Value, A::Error> {
        drain_sequence(sequence).map(|()| Value::Other)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(Value::Other)
    }
}

impl<'de> Deserialize<'de> for Item {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(AnyItem)
    }
}

struct AnyItem;

impl<'de> Visitor<'de> for AnyItem {
    type Value = Item;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an item")
    }

    leave_out!(Item(RawEntry::default());
        visit_bool: bool, visit_u64: u64, visit_i64: i64, visit_f64: f64, visit_str: &str);

    fn visit_seq<A: SeqAccess<'de>>(self, sequence: A) -> Result<Item, A::Error> {
        drain_sequence(sequence).map(|()| Item(RawEntry::default()))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Item, A::Error> {
        let link = |href| RawLink { href, base: None };
        let mut external = None;
        let mut entry = RawEntry {
            id_is_link: true,
            ..RawEntry::default()
        };
        while let Some(key) = map.next_key::<String>()? {
            if !FIELDS.contains(&key.as_str()) {
                map.next_value::<IgnoredAny>()?;
                continue;
            }
            let value = map.next_value::<Value>()?;
            match key.as_str() {
                "id" => entry.id = value.id(),
                "url" => entry.link = value.text().map(link),
                "external_url" => external = value.text(),
                "title" => entry.title = value.text(),
                "date_published" => entry.published = value.text(),
                _ => entry.updated = value.text(),
            }
        }
        entry.link = entry.link.or(external.map(link));
        Ok(Item(entry))
    }
}

impl<'de> Deserialize<'de> for Items {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_seq(List)
    }
}

struct List;

impl<'de> Visitor<'de> for List {
    type Value = Items;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a list of items")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut list: A) -> Result<Items, A::Error> {
        let mut items = Items::default();
        while items.entries.len() < MAX_RAW_ENTRIES {
            let Some(Item(entry)) = list.next_element()? else {
                return Ok(items);
            };
            items.entries.push(entry);
        }
        items.incomplete = list.next_element::<IgnoredAny>()?.is_some();
        drain_sequence(list)?;
        Ok(items)
    }
}

/// Reads `source`, which starts with a brace.
pub(crate) fn parse(source: &str) -> Result<RawFeed, FeedError> {
    let refused = if source.contains(VERSION_HOST) {
        FeedError::Malformed
    } else {
        FeedError::NotAFeed
    };
    let document: Document = serde_json::from_str(source).map_err(|_| refused)?;
    let version = document.version.text().unwrap_or_default();
    if !version.contains(VERSION_HOST) {
        return Err(FeedError::NotAFeed);
    }
    let site = document.home_page_url.text();
    Ok(RawFeed {
        title: document.title.text(),
        site: site.map(|href| RawLink { href, base: None }),
        entries: document.items.entries,
        incomplete: document.items.incomplete,
        refresh_seconds: None,
    })
}
