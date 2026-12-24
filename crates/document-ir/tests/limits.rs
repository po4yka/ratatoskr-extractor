//! Parser resource boundaries.

use std::time::{Duration, Instant};

use extractor_document_ir::{
    DocumentIrError, HtmlDocumentInput, HtmlExtraction, ParseLimits, from_html,
};
use ratatoskr_document_contracts::DocumentAddress;
use ratatoskr_identifiers::{
    BlobOwner, BlobRef, ContentDigest, DigestAlgorithm, DigestHex, MediaType, UserId,
};

type Parsed = Result<HtmlExtraction, DocumentIrError>;

fn parse(
    bytes: &[u8],
    charset: Option<&'static str>,
    limits: ParseLimits,
) -> Result<Parsed, Box<dyn std::error::Error>> {
    let source = BlobRef {
        owner_service: BlobOwner::parse("ratatoskr-extractor")?,
        digest: ContentDigest {
            algorithm: DigestAlgorithm::Sha256,
            hex: DigestHex::parse(&"b".repeat(64))?,
        },
        media_type: MediaType::parse("text/html")?,
        length_bytes: 221,
    };
    Ok(from_html(
        HtmlDocumentInput {
            owner: UserId::parse("018f0000-0000-7000-8000-000000000100")?,
            source_address: DocumentAddress::parse("https://example.com/pathological")?,
            source_blob: source,
            transport_charset: charset,
            bytes,
        },
        limits,
    ))
}

#[test]
fn node_budget_refuses_pathological_html() -> Result<(), Box<dyn std::error::Error>> {
    let result = parse(
        b"<html><body><div><span>a</span><span>b</span><span>c</span><span>d</span><span>e</span></div></body></html>",
        None,
        ParseLimits {
            max_input_bytes: 4_096,
            max_dom_nodes: 5,
        },
    )?;
    assert!(matches!(result, Err(DocumentIrError::ResourceLimit)));
    Ok(())
}

#[test]
fn attributes_have_a_budget_of_their_own() -> Result<(), Box<dyn std::error::Error>> {
    let limits = ParseLimits {
        max_input_bytes: 4_096,
        max_dom_nodes: 10,
    };
    let page = |attributes: usize| {
        let attributes = (0..attributes).map(|index| format!(" a{index}"));
        format!("<p{}>text", attributes.collect::<String>())
    };
    // Eight attributes for each permitted node.
    let within = parse(page(80).as_bytes(), None, limits)?;
    assert!(!matches!(within, Err(DocumentIrError::ResourceLimit)));
    let above = parse(page(81).as_bytes(), None, limits)?;
    assert!(matches!(above, Err(DocumentIrError::ResourceLimit)));
    Ok(())
}

#[test]
fn the_input_limit_also_applies_to_the_decoded_text() -> Result<(), Box<dyn std::error::Error>> {
    // Each of these windows-1251 letters takes one byte, and two in UTF-8.
    let page = vec![0xE0_u8; 3_000];
    let limits = ParseLimits {
        max_input_bytes: 4_096,
        max_dom_nodes: 10,
    };
    let result = parse(&page, Some("windows-1251"), limits)?;
    assert!(matches!(result, Err(DocumentIrError::ResourceLimit)));
    Ok(())
}

/// A page with enough prose for every strategy, and `markup` after it.
fn article(markup: &str) -> String {
    let prose = "The raven flies over the town each morning and tells its keeper everything. ";
    format!(
        "<title>Raven</title><article><h1>Raven</h1><p>{}</p>{markup}",
        prose.repeat(20)
    )
}

/// The shortest of three parses, because another process can only make one longer.
fn parse_time(page: &str) -> Result<Duration, Box<dyn std::error::Error>> {
    let limits = ParseLimits {
        max_input_bytes: 50 * 1_024 * 1_024,
        max_dom_nodes: 250_000,
    };
    let mut shortest = Duration::MAX;
    for _ in 0..3 {
        let start = Instant::now();
        parse(page.as_bytes(), Some("utf-8"), limits)?.map_err(|error| error.to_string())?;
        shortest = shortest.min(start.elapsed());
    }
    Ok(shortest)
}

#[test]
fn a_long_piece_without_a_tag_takes_linear_time() -> Result<(), Box<dyn std::error::Error>> {
    let page = |mebibytes: usize| {
        let script = "a".repeat(mebibytes * 1_024 * 1_024);
        article(&format!("<script>{script}</script>"))
    };
    let (short, long) = (parse_time(&page(2))?, parse_time(&page(8))?);
    // Four times the text: linear time is 4 times longer, quadratic time 16 times.
    assert!(long < short * 9, "2 MiB took {short:?}, 8 MiB {long:?}");
    Ok(())
}

const SMALL: ParseLimits = ParseLimits {
    max_input_bytes: 1_024 * 1_024,
    max_dom_nodes: 10_000,
};

#[test]
fn markup_that_costs_quadratic_time_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    let numbered = |open: &str, close: &str| {
        (0..8_000)
            .map(|index| format!("{open} a{index}{close}"))
            .collect::<Vec<_>>()
            .concat()
    };
    let deep = "<span>".repeat(4_000);
    let pages = [
        ("attributes of one tag", format!("<i{}>x", numbered("", ""))),
        (
            "attributes of an end tag",
            format!("</i{}>x", numbered("", "")),
        ),
        ("attributes of a tag without an end", {
            format!("<i{}", numbered("", ""))
        }),
        ("attributes of later html tags", numbered("<html", ">")),
        ("end tags of nothing", {
            format!("{deep}{}", "</x>".repeat(8_000))
        }),
        ("containers in containers", "<div>x".repeat(3_000)),
        ("chrome in containers", "<div><nav>".repeat(500)),
        ("headings in headings", "<div><h1>".repeat(500)),
    ];
    for (shape, markup) in pages {
        let result = parse(article(&markup).as_bytes(), None, SMALL)?;
        assert!(
            matches!(result, Err(DocumentIrError::ResourceLimit)),
            "{shape}"
        );
    }
    Ok(())
}

#[test]
fn text_that_only_looks_like_a_tag_is_not_refused() -> Result<(), Box<dyn std::error::Error>> {
    let words = "a ".repeat(8_000);
    let pages = [
        ("a script", format!("<script>i<n {words}</script>")),
        ("a comment", format!("<!-- <n {words} -->")),
        ("a text field", format!("<textarea><n {words}</textarea>")),
        ("an attribute", format!("<i title='<n {words}'>x</i>")),
        ("text", format!("1 < 2 {words}")),
    ];
    for (shape, markup) in pages {
        assert!(
            parse(article(&markup).as_bytes(), None, SMALL)?.is_ok(),
            "{shape}"
        );
    }
    Ok(())
}
