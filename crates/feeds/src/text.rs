//! Plain text from the escaped, marked-up and damaged text of feeds.

use quick_xml::escape::resolve_html5_entity;

use crate::MAX_TITLE_CHARS;

/// Longest reference that is looked up, without `&` and `;`. The longest name of HTML has 31.
const MAX_REFERENCE_BYTES: usize = 32;
/// Elements that a title loses without a trace.
const INLINE: [&str; 27] = [
    "a", "abbr", "b", "bdi", "big", "cite", "code", "del", "dfn", "em", "font", "i", "ins", "kbd",
    "mark", "nobr", "q", "s", "small", "span", "strike", "strong", "sub", "sup", "tt", "u", "wbr",
];
/// Elements that part words.
const BLOCKS: [&str; 13] = [
    "br", "div", "p", "img", "h1", "h2", "h3", "h4", "h5", "h6", "li", "ul", "ol",
];

/// Collapses white space and control characters, and cuts the text to the length of a title.
pub(crate) fn title(raw: &str) -> Option<String> {
    let mut text = String::new();
    let mut length = 0_usize;
    for word in raw.split(|ch: char| ch.is_whitespace() || ch.is_control()) {
        if word.is_empty() {
            continue;
        }
        let separator = usize::from(!text.is_empty());
        if length + separator >= MAX_TITLE_CHARS {
            break;
        }
        if separator == 1 {
            text.push(' ');
        }
        length += separator;
        for ch in word.chars().take(MAX_TITLE_CHARS - length) {
            text.push(ch);
            length += 1;
        }
    }
    (!text.is_empty()).then_some(text)
}

/// Removes the tags of a title that is HTML, and then decodes its references once.
///
/// Only elements that occur in titles count as tags, so `Vec<T>` stays what the author wrote.
pub(crate) fn from_html(html: &str) -> String {
    let mut text = String::with_capacity(html.len());
    let mut rest = html;
    while let Some((before, after)) = rest.split_once('<') {
        text.push_str(before);
        if let Some((separator, tail)) = tag(after) {
            text.push_str(separator);
            rest = tail;
        } else {
            text.push('<');
            rest = after;
        }
    }
    text.push_str(rest);
    decode(&text)
}

/// Reads a known tag after its `<`: what takes its place, and the text that follows it.
fn tag(after: &str) -> Option<(&'static str, &str)> {
    let body = after.strip_prefix('/').unwrap_or(after);
    let end = body.find(|ch: char| !ch.is_ascii_alphanumeric())?;
    let (name, attributes) = body.split_at(end);
    let separator = if INLINE.iter().any(|known| name.eq_ignore_ascii_case(known)) {
        ""
    } else if BLOCKS.iter().any(|known| name.eq_ignore_ascii_case(known)) {
        " "
    } else {
        return None;
    };
    // The next `<` ends the search, so that many open tags do not read the text many times.
    let end = attributes.find(['>', '<'])?;
    let (_, tail) = attributes.split_at(end);
    Some((separator, tail.strip_prefix('>')?))
}

/// Decodes the references of XML and HTML. What is no reference stays as it is.
pub(crate) fn decode(raw: &str) -> String {
    let mut text = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some((before, after)) = rest.split_once('&') {
        text.push_str(before);
        let window = after.floor_char_boundary(MAX_REFERENCE_BYTES + 1);
        let found = after
            .split_at(window)
            .0
            .find(';')
            .and_then(|end| after.split_at_checked(end))
            .and_then(|(name, tail)| Some((reference(name)?, tail.strip_prefix(';')?)));
        if let Some((value, tail)) = found {
            text.push_str(&value);
            rest = tail;
        } else {
            text.push('&');
            rest = after;
        }
    }
    text.push_str(rest);
    text
}

/// The text of a reference without its `&` and `;`. No entity of the document is ever looked up.
pub(crate) fn reference(name: &str) -> Option<String> {
    let Some(number) = name.strip_prefix('#') else {
        return resolve_html5_entity(name).map(str::to_owned);
    };
    let code = match number.strip_prefix(['x', 'X']) {
        Some(digits) => u32::from_str_radix(digits, 16),
        None => number.parse(),
    }
    .ok()?;
    // Feeds made on Windows number the characters of windows-1252, and HTML reads them so.
    if let Ok(byte @ 0x80..=0x9F) = u8::try_from(code) {
        let bytes = [byte];
        let (decoded, _) = encoding_rs::WINDOWS_1252.decode_without_bom_handling(&bytes);
        return Some(decoded.into_owned());
    }
    char::from_u32(code)
        .filter(|ch| *ch != '\0')
        .map(String::from)
}
