//! Character encoding of a fetched page, decided in the order of the HTML Standard.
//!
//! The declaration is found by a scan of the raw bytes, not by a parse: the DOM is still built once,
//! from the decoded text.

use std::borrow::Cow;

use encoding_rs::{
    Encoding, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1251, WINDOWS_1252, X_USER_DEFINED,
};

/// Bytes searched for a `<meta>` declaration. The standard asks authors to put it in the first 1024
/// bytes, but browsers also obey a later one in the head, after inline styles for example.
const META_SCAN_BYTES: usize = 64 * 1_024;

/// Elements whose content is text, so that a tag inside them declares nothing.
const TEXT_ELEMENTS: [&[u8]; 3] = [b"script", b"style", b"title"];

/// Returns the Encoding Standard name of the `charset` parameter of a `Content-Type` value.
///
/// The result is `None` when the parameter is absent or names no known encoding, so a server cannot
/// put its own text into a record of this value.
#[must_use]
pub fn declared_charset(content_type: &str) -> Option<&'static str> {
    content_type
        .split(';')
        .skip(1)
        .filter_map(|parameter| parameter.split_once('='))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("charset"))
        .and_then(|(_, value)| Encoding::for_label(value.trim().trim_matches('"').as_bytes()))
        .map(Encoding::name)
}

/// Decodes the bytes of one HTML page into text.
///
/// The first of these that exists decides: a byte order mark, `transport_charset`, a `<meta>`
/// declaration in the head, and last the fallback. The fallback is UTF-8 when the bytes have at
/// least as many well-formed multi-byte characters as damaged sequences, otherwise windows-1251 when
/// the bytes read as Cyrillic words, otherwise windows-1252.
/// A sequence that the chosen encoding cannot read becomes U+FFFD, and no input is an error.
#[must_use]
pub fn decode_html<'a>(bytes: &'a [u8], transport_charset: Option<&str>) -> Cow<'a, str> {
    if let Some((encoding, mark_length)) = Encoding::for_bom(bytes) {
        let content = bytes.get(mark_length..).unwrap_or_default();
        return encoding.decode_without_bom_handling(content).0;
    }
    transport_charset
        .and_then(|label| Encoding::for_label(label.as_bytes()))
        .or_else(|| meta_encoding(bytes))
        .unwrap_or_else(|| fallback_encoding(bytes))
        .decode_without_bom_handling(bytes)
        .0
}

/// Decodes the bytes of one feed, which is XML or JSON, into text.
///
/// Feeds name a wrong encoding more often than pages, so a name counts only when the bytes agree. A
/// byte order mark decides first. Bytes with characters outside ASCII that are valid UTF-8 are
/// UTF-8, whatever name they carry: text in another encoding is never valid by chance. Then the
/// first name that is not UTF-8 decides, `transport_charset` before the XML declaration, and last
/// the fallback of [`decode_html`].
#[must_use]
pub fn decode_xml<'a>(bytes: &'a [u8], transport_charset: Option<&str>) -> Cow<'a, str> {
    if let Some((encoding, mark_length)) = Encoding::for_bom(bytes) {
        let content = bytes.get(mark_length..).unwrap_or_default();
        return encoding.decode_without_bom_handling(content).0;
    }
    if !bytes.is_ascii()
        && let Ok(text) = std::str::from_utf8(bytes)
    {
        return Cow::Borrowed(text);
    }
    transport_charset
        .and_then(|label| Encoding::for_label(label.as_bytes()))
        .into_iter()
        .chain(declaration_encoding(bytes))
        .find(|encoding| *encoding != UTF_8)
        .unwrap_or_else(|| fallback_encoding(bytes))
        .decode_without_bom_handling(bytes)
        .0
}

/// Reads the `encoding` of an XML declaration at the start of the bytes.
fn declaration_encoding(bytes: &[u8]) -> Option<&'static Encoding> {
    let start = bytes.trim_ascii_start().strip_prefix(b"<?xml")?;
    let mut scan = Scanner { rest: start };
    while let Some((name, value)) = scan.attribute() {
        if name == b"encoding" {
            // These bytes were readable as ASCII, so they are not UTF-16.
            return Encoding::for_label(value)
                .filter(|encoding| *encoding != UTF_16LE && *encoding != UTF_16BE);
        }
    }
    None
}

fn fallback_encoding(bytes: &[u8]) -> &'static Encoding {
    let mut characters = 0_usize;
    let mut damaged = 0_usize;
    for chunk in bytes.utf8_chunks() {
        characters += chunk.valid().chars().filter(|ch| !ch.is_ascii()).count();
        damaged += usize::from(!chunk.invalid().is_empty());
    }
    if characters >= damaged {
        UTF_8
    } else if reads_as_cyrillic(bytes) {
        WINDOWS_1251
    } else {
        WINDOWS_1252
    }
}

/// Whether bytes that are not UTF-8 are words of windows-1251 rather than of windows-1252.
///
/// Both encodings have their letters from 0xC0 on. In a Western language such a letter stands
/// between ASCII letters, while a Cyrillic word has only such letters. So most of them must be in
/// runs of three or more, and most must be in the half that windows-1251 uses for small letters.
fn reads_as_cyrillic(bytes: &[u8]) -> bool {
    let mut letters = 0_usize;
    let mut small = 0_usize;
    let mut in_words = 0_usize;
    for run in bytes.split(|byte| *byte < 0xC0) {
        letters += run.len();
        small += run.iter().filter(|byte| **byte >= 0xE0).count();
        if run.len() >= 3 {
            in_words += run.len();
        }
    }
    in_words * 2 > letters && small * 2 > letters
}

/// Finds the first usable `<meta>` declaration before the body.
fn meta_encoding(bytes: &[u8]) -> Option<&'static Encoding> {
    let mut scan = Scanner {
        rest: bytes.get(..META_SCAN_BYTES).unwrap_or(bytes),
    };
    loop {
        scan.skip_past(b"<")?;
        if scan.rest.starts_with(b"!--") {
            // The two dashes that open a comment may also close it.
            scan.advance(1);
            scan.skip_past(b"-->")?;
            continue;
        }
        let name = scan.tag_name();
        if name.is_empty() {
            continue;
        }
        if name == b"body" {
            return None;
        }
        let mut declaration = MetaDeclaration::default();
        while let Some((attribute, value)) = scan.attribute() {
            declaration.read(&attribute, value);
        }
        if name == b"meta"
            && let Some(encoding) = declaration.encoding()
        {
            return Some(encoding);
        }
        if let Some(element) = TEXT_ELEMENTS.iter().find(|element| name == **element) {
            scan.skip_to_end_tag(element)?;
        }
    }
}

/// What the attributes of one `<meta>` element say about the encoding. The first attribute of a
/// name wins, as in the HTML parser.
#[derive(Default)]
struct MetaDeclaration<'a> {
    pragma: Option<bool>,
    content: Option<&'a [u8]>,
    charset: Option<&'a [u8]>,
}

impl<'a> MetaDeclaration<'a> {
    fn read(&mut self, attribute: &[u8], value: &'a [u8]) {
        match attribute {
            b"http-equiv" => {
                self.pragma
                    .get_or_insert(value.eq_ignore_ascii_case(b"content-type"));
            }
            b"content" => {
                self.content.get_or_insert(value);
            }
            b"charset" => {
                self.charset.get_or_insert(value);
            }
            _ => {}
        }
    }

    fn encoding(&self) -> Option<&'static Encoding> {
        let label = match (self.charset, self.pragma) {
            (Some(label), _) => label,
            (None, Some(true)) => content_charset(self.content?)?,
            (None, _) => return None,
        };
        let encoding = Encoding::for_label(label)?;
        // These bytes were readable as ASCII, so the page is not UTF-16 whatever it claims.
        Some(if encoding == UTF_16LE || encoding == UTF_16BE {
            UTF_8
        } else if encoding == X_USER_DEFINED {
            WINDOWS_1252
        } else {
            encoding
        })
    }
}

/// Reads the label out of `content="text/html; charset=..."`.
fn content_charset(content: &[u8]) -> Option<&[u8]> {
    let mut scan = Scanner { rest: content };
    loop {
        let position = scan
            .rest
            .windows(b"charset".len())
            .position(|window| window.eq_ignore_ascii_case(b"charset"))?;
        scan.advance(position + b"charset".len());
        scan.skip_while(|byte| byte.is_ascii_whitespace());
        if scan.rest.first() == Some(&b'=') {
            scan.advance(1);
            scan.skip_while(|byte| byte.is_ascii_whitespace());
            return scan.value(|byte| byte.is_ascii_whitespace() || byte == b';');
        }
    }
}

/// A forward-only reader of the raw bytes; every step consumes input or ends the scan.
struct Scanner<'a> {
    rest: &'a [u8],
}

impl<'a> Scanner<'a> {
    fn advance(&mut self, count: usize) {
        self.rest = self.rest.get(count..).unwrap_or_default();
    }

    fn take_until(&mut self, end: impl Fn(u8) -> bool) -> &'a [u8] {
        let length = self
            .rest
            .iter()
            .position(|byte| end(*byte))
            .unwrap_or(self.rest.len());
        let (taken, rest) = self.rest.split_at(length);
        self.rest = rest;
        taken
    }

    fn skip_while(&mut self, skipped: impl Fn(u8) -> bool) {
        self.take_until(|byte| !skipped(byte));
    }

    fn skip_past(&mut self, needle: &[u8]) -> Option<()> {
        let position = self
            .rest
            .windows(needle.len())
            .position(|window| window == needle)?;
        self.advance(position + needle.len());
        Some(())
    }

    fn skip_to_end_tag(&mut self, element: &[u8]) -> Option<()> {
        loop {
            self.skip_past(b"</")?;
            if self
                .rest
                .get(..element.len())
                .is_some_and(|name| name.eq_ignore_ascii_case(element))
            {
                return Some(());
            }
        }
    }

    /// Reads the lower-case name of a start tag; it is empty for an end tag and for plain text.
    fn tag_name(&mut self) -> Vec<u8> {
        if !self.rest.first().is_some_and(u8::is_ascii_alphabetic) {
            return Vec::new();
        }
        self.take_until(|byte| byte.is_ascii_whitespace() || matches!(byte, b'/' | b'>'))
            .to_ascii_lowercase()
    }

    /// Reads the next attribute of the current tag, with its name in lower case.
    fn attribute(&mut self) -> Option<(Vec<u8>, &'a [u8])> {
        self.skip_while(|byte| byte.is_ascii_whitespace() || byte == b'/');
        if self.rest.first().is_none_or(|byte| *byte == b'>') {
            return None;
        }
        // A leading `=` belongs to the name, so that every call makes progress.
        let leading = usize::from(self.rest.first() == Some(&b'='));
        let start = self.rest;
        self.advance(leading);
        let tail = self
            .take_until(|byte| byte.is_ascii_whitespace() || matches!(byte, b'/' | b'>' | b'='));
        let name = start.get(..leading + tail.len())?.to_ascii_lowercase();
        self.skip_while(|byte| byte.is_ascii_whitespace());
        if self.rest.first() != Some(&b'=') {
            return Some((name, &[]));
        }
        self.advance(1);
        self.skip_while(|byte| byte.is_ascii_whitespace());
        let value = self.value(|byte| byte.is_ascii_whitespace() || byte == b'>')?;
        Some((name, value))
    }

    /// Reads a quoted value, or an unquoted one that ends where `end` says. An unclosed quote has
    /// no value and ends the scan.
    fn value(&mut self, end: impl Fn(u8) -> bool) -> Option<&'a [u8]> {
        match self.rest.first() {
            Some(&quote @ (b'"' | b'\'')) => {
                self.advance(1);
                let value = self.take_until(|byte| byte == quote);
                if self.rest.is_empty() {
                    return None;
                }
                self.advance(1);
                Some(value)
            }
            _ => Some(self.take_until(end)),
        }
    }
}
