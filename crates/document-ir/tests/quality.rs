//! Deterministic candidate quality behavior.

use extractor_document_ir::{
    HtmlDocumentInput, ParseLimits, QualityMetrics, QualityReason, from_html,
};
use ratatoskr_document_contracts::DocumentAddress;
use ratatoskr_identifiers::{
    BlobOwner, BlobRef, ContentDigest, DigestAlgorithm, DigestHex, MediaType, UserId,
};

#[test]
fn evaluation_is_repeatable_with_stable_ties() -> Result<(), Box<dyn std::error::Error>> {
    let html = format!(
        "<html><head><title>Forest Notes</title></head><body><article><h1>Forest Notes</h1><p>{}</p></article></body></html>",
        "a".repeat(120)
    );
    let evaluate = || {
        from_html(
            HtmlDocumentInput {
                owner: UserId::parse("018f0000-0000-7000-8000-000000000100")?,
                source_address: DocumentAddress::parse("https://example.com/tie")?,
                source_blob: blob_ref()?,
                transport_charset: None,
                bytes: html.as_bytes(),
            },
            ParseLimits {
                max_input_bytes: 4_096,
                max_dom_nodes: 128,
            },
        )
        .map_err(Box::<dyn std::error::Error>::from)
    };

    let first = evaluate()?;
    let second = evaluate()?;
    assert_eq!(first.candidates, second.candidates);
    assert_eq!(first.candidates.len(), 3);
    for candidate in &first.candidates {
        assert_eq!(candidate.evaluator_version, "quality_v1");
        assert_eq!(
            candidate.metrics,
            QualityMetrics {
                text_characters: 132,
                paragraph_count: 1,
                text_volume: 132,
                paragraph_distribution: 50,
                non_link_share: 200,
                non_boilerplate_share: 200,
                title_agreement: 100,
            }
        );
        assert_eq!(candidate.score, 682);
        assert!(candidate.accepted);
        assert_eq!(candidate.reasons, [QualityReason::Accepted]);
    }
    let selected = first
        .candidates
        .iter()
        .find(|candidate| candidate.selected)
        .ok_or("no candidate was selected")?;
    assert_eq!(selected.strategy, "semantic");
    assert_eq!(
        first
            .candidates
            .iter()
            .filter(|candidate| candidate.selected)
            .count(),
        1
    );
    Ok(())
}

#[test]
fn login_shell_is_rejected() -> Result<(), Box<dyn std::error::Error>> {
    let result = from_html(
        HtmlDocumentInput {
            owner: UserId::parse("018f0000-0000-7000-8000-000000000100")?,
            source_address: DocumentAddress::parse("https://example.com/login")?,
            source_blob: blob_ref()?,
            transport_charset: None,
            bytes: b"<html><head><title>Sign in</title></head><body><main><h1>Sign in</h1><p>Accept cookies to continue.</p></main></body></html>",
        },
        ParseLimits {
            max_input_bytes: 4_096,
            max_dom_nodes: 128,
        },
    );

    match result {
        Err(extractor_document_ir::DocumentIrError::LowQuality { candidates }) => {
            assert_eq!(candidates.len(), 3);
            assert!(candidates.iter().all(|candidate| !candidate.selected));
            assert!(
                candidates
                    .iter()
                    .all(|candidate| { candidate.reasons.contains(&QualityReason::TooShort) })
            );
            Ok(())
        }
        Ok(_) => Err("the login shell was accepted".into()),
        Err(error) => Err(format!("unexpected extraction error: {error}").into()),
    }
}

fn blob_ref() -> Result<BlobRef, Box<dyn std::error::Error>> {
    Ok(BlobRef {
        owner_service: BlobOwner::parse("ratatoskr-extractor")?,
        digest: ContentDigest {
            algorithm: DigestAlgorithm::Sha256,
            hex: DigestHex::parse(
                "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd",
            )?,
        },
        media_type: MediaType::parse("text/html")?,
        length_bytes: 256,
    })
}
