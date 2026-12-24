//! Parser resource boundaries.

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
