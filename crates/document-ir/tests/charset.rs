//! Which character encoding turns the fetched bytes of a page into text.

use encoding_rs::{Encoding, KOI8_R, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1251, WINDOWS_1252};
use extractor_document_ir::{declared_charset, decode_html};

const TEXT: &str = "Ворон вернулся с вестью";

fn encoded(encoding: &'static Encoding, html: &str) -> Vec<u8> {
    let (bytes, _, unmappable) = encoding.encode(html);
    assert!(
        !unmappable,
        "the fixture text exists in {}",
        encoding.name()
    );
    bytes.into_owned()
}

/// The page as a browser would read it when only its own bytes are known.
fn undeclared(html: &str, encoding: &'static Encoding) -> String {
    decode_html(&encoded(encoding, html), None).into_owned()
}

#[test]
fn the_content_type_header_names_the_encoding() {
    for (header, expected) in [
        ("text/html; charset=windows-1251", Some("windows-1251")),
        ("text/html;charset=\"KOI8-R\"", Some("KOI8-R")),
        (
            "Text/HTML; boundary=x; Charset = cp1251 ",
            Some("windows-1251"),
        ),
        ("text/html; charset=latin1", Some("windows-1252")),
        ("text/html; charset='utf-8'", None),
        ("text/html; charset=no-such-encoding", None),
        ("text/html; xcharset=windows-1251", None),
        ("text/html", None),
        ("", None),
    ] {
        assert_eq!(declared_charset(header), expected, "{header}");
    }
}

#[test]
fn a_page_without_a_meta_element_is_read_in_the_encoding_of_the_header() {
    let html = format!("<p>{TEXT}</p>");
    for encoding in [WINDOWS_1251, KOI8_R] {
        let bytes = encoded(encoding, &html);
        assert_eq!(decode_html(&bytes, Some(encoding.name())), html);
    }
}

#[test]
fn a_meta_element_names_the_encoding_when_the_header_does_not() {
    for (declaration, encoding) in [
        ("<meta charset=windows-1251>", WINDOWS_1251),
        ("<META CHARSET = 'koi8-r' />", KOI8_R),
        (
            "<meta http-equiv=\"Content-Type\" content=\"text/html; charset=windows-1251\">",
            WINDOWS_1251,
        ),
        (
            "<meta content='text/html; charset=koi8-r' http-equiv=content-type>",
            KOI8_R,
        ),
    ] {
        let html = format!("<!doctype html><html><head>{declaration}</head><p>{TEXT}</p></html>");
        assert_eq!(undeclared(&html, encoding), html, "{declaration}");
    }
}

#[test]
fn the_order_is_byte_order_mark_then_header_then_meta() {
    let html = format!("<meta charset=koi8-r><p>{TEXT}</p>");

    let bytes = encoded(WINDOWS_1251, &html);
    assert_eq!(
        decode_html(&bytes, Some("windows-1251")),
        html,
        "the header wins over the meta element"
    );

    let mut marked = b"\xEF\xBB\xBF".to_vec();
    marked.extend_from_slice(html.as_bytes());
    assert_eq!(
        decode_html(&marked, Some("windows-1251")),
        html,
        "the mark wins over both and is not part of the text"
    );
}

#[test]
fn a_utf_16_page_is_read_by_its_byte_order_mark() {
    let html = format!("<p>{TEXT}</p>");
    let little = std::iter::once(0xFEFF)
        .chain(html.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    let big = std::iter::once(0xFEFF)
        .chain(html.encode_utf16())
        .flat_map(u16::to_be_bytes)
        .collect::<Vec<_>>();
    assert_eq!(decode_html(&little, None), html, "{}", UTF_16LE.name());
    assert_eq!(decode_html(&big, None), html, "{}", UTF_16BE.name());
}

#[test]
fn an_unknown_header_label_leaves_the_decision_to_the_meta_element() {
    let html = format!("<meta charset=windows-1251><p>{TEXT}</p>");
    let bytes = encoded(WINDOWS_1251, &html);
    assert_eq!(decode_html(&bytes, Some("no-such-encoding")), html);
}

#[test]
fn a_meta_element_that_no_browser_would_read_is_ignored() {
    for decoy in [
        "<!-- <meta charset=windows-1251> -->",
        "<script>var s = '<meta charset=windows-1251>';</script>",
        "<title><meta charset=windows-1251></title>",
        "<div title='<meta charset=windows-1251>'></div>",
        "<meta name=description content='text/html; charset=windows-1251'>",
        "<metadata charset=windows-1251>",
        "<body><meta charset=windows-1251>",
    ] {
        let html = format!("<html>{decoy}<p>{TEXT}</p>");
        assert_eq!(undeclared(&html, UTF_8), html, "{decoy}");
    }
}

#[test]
fn a_meta_element_that_claims_utf_16_means_utf_8() {
    // The bytes of the element were readable as ASCII, so the page cannot be UTF-16.
    let html = format!("<meta charset=utf-16le><p>{TEXT}</p>");
    assert_eq!(undeclared(&html, UTF_8), html);
}

#[test]
fn an_undeclared_page_in_windows_1251_is_readable() {
    for html in [
        format!("<title>Вести</title><p>{TEXT}, и Ёж в этом уверен.</p>"),
        "<p>The town is called Калуга in Russian.</p>".to_owned(),
    ] {
        assert_eq!(undeclared(&html, WINDOWS_1251), html);
    }
}

#[test]
fn an_undeclared_western_page_stays_windows_1252() {
    for html in [
        "<p>Une armée créée à Noël, où l’été dure…</p>",
        "<p>Größe, Übermut, Straße, «Ærøskøbing», smörgåsbord, mañana, coração, não</p>",
        // Letters without words around them, as in a table of characters or a line of them.
        "<p>ÀÁÂÃÄÅ ÈÉÊË ÌÍÎÏ</p><p>ÄÄÄÄÄÄÄÄÄÄÄÄ</p>",
        "<p>© 2004 – 20 €</p>",
    ] {
        assert_eq!(undeclared(html, WINDOWS_1252), html);
    }
}

#[test]
fn an_undeclared_page_is_utf_8_when_its_bytes_say_so_and_windows_1252_otherwise() {
    let html = format!("<p>{TEXT}</p>");
    assert_eq!(undeclared(&html, UTF_8), html);

    let western = "<p>Déjà vu à la crème brûlée</p>";
    assert_eq!(undeclared(western, WINDOWS_1252), western);

    // One damaged character must not turn a UTF-8 page into noise.
    let mut damaged = html.into_bytes();
    damaged.extend_from_slice(b"<p>\xD0</p>");
    assert_eq!(
        decode_html(&damaged, None),
        format!("<p>{TEXT}</p><p>\u{FFFD}</p>")
    );
}

#[test]
fn hostile_declarations_end_without_a_result() {
    let html = format!("<p>{TEXT}</p>");
    for hostile in [
        "<",
        "<!--",
        "<meta",
        "<meta ",
        "<meta charset",
        "<meta charset=",
        "<meta charset='x",
        "<script>",
        "<title>",
        "<meta content=charset",
        "</",
        "<a b='",
    ] {
        let page = format!("{html}{hostile}");
        assert_eq!(undeclared(&page, UTF_8), page, "{hostile}");
        assert_eq!(
            undeclared(&hostile.repeat(20_000), UTF_8).len(),
            hostile.len() * 20_000
        );
    }
}
