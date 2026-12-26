#![forbid(unsafe_code)]

//! Bounded parse-once HTML conversion into the shared Document IR contract.

mod alternate;
mod candidate;
mod charset;
mod convert;
mod dom;
mod parse;
mod table;

use ratatoskr_document_contracts::{
    Document, DocumentAddress, DocumentBlock, DocumentListItem, DocumentProvenance,
    ExtractionStrategy, LanguageTag,
};
use ratatoskr_identifiers::{
    BlobRef, BlockId, ContentDigest, DigestAlgorithm, DigestHex, DocumentId, UserId,
};
use sha2::{Digest as _, Sha256};

use crate::dom::Element;

pub use crate::alternate::{AlternateLink, AlternateLinks, alternate_links};
pub use crate::charset::{declared_charset, decode_html, decode_xml};

/// Reads of a node by the strategies allowed for each allowed node.
const READS_PER_NODE: usize = 40;
/// Nodes allowed in one text field of a provider.
const FRAGMENT_NODES: usize = 10_000;

/// Fixed-point components recorded for one quality decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QualityMetrics {
    /// Normalized candidate characters.
    pub text_characters: u32,
    /// Paragraph blocks in the candidate.
    pub paragraph_count: u16,
    /// Text-volume contribution, at most 300.
    pub text_volume: u16,
    /// Paragraph-distribution contribution, at most 200.
    pub paragraph_distribution: u16,
    /// Non-link-text contribution, at most 200.
    pub non_link_share: u16,
    /// Non-boilerplate-text contribution, at most 200.
    pub non_boilerplate_share: u16,
    /// Title-agreement contribution, at most 100.
    pub title_agreement: u16,
}

/// Stable explanation attached to one quality score.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualityReason {
    /// Candidate meets the current acceptance thresholds.
    Accepted,
    /// Candidate does not contain the minimum normalized text.
    TooShort,
    /// Candidate score is below the current threshold.
    BelowThreshold,
}

/// One named in-memory candidate produced from the shared DOM.
#[derive(Debug, Clone, PartialEq)]
pub struct CandidateDecision {
    /// Stable extraction strategy name.
    pub strategy: String,
    /// Ordered blocks proposed by the strategy.
    pub blocks: Vec<DocumentBlock>,
    /// Stable evaluator implementation version.
    pub evaluator_version: &'static str,
    /// Bounded fixed-point quality components.
    pub metrics: QualityMetrics,
    /// Total score from 0 through 1000.
    pub score: u16,
    /// Whether this candidate meets both acceptance thresholds.
    pub accepted: bool,
    /// Stable bounded decision reasons.
    pub reasons: Vec<QualityReason>,
    /// Whether this candidate supplied the output Document IR.
    pub selected: bool,
}

/// Selected Document IR plus every candidate considered from the same DOM.
#[derive(Debug, Clone, PartialEq)]
pub struct HtmlExtraction {
    /// Shared Document IR built from the selected candidate.
    pub document: Document,
    /// Candidate decisions in stable strategy priority order.
    pub candidates: Vec<CandidateDecision>,
}

/// Builds an intermediate heading before [`assemble_document`] assigns its revision-bound ID.
#[must_use]
pub fn heading_block(level: u8, text: String) -> DocumentBlock {
    DocumentBlock::Heading {
        block_id: BlockId(uuid::Uuid::nil()),
        level,
        text,
    }
}

/// Builds an intermediate paragraph before [`assemble_document`] assigns its revision-bound ID.
#[must_use]
pub fn paragraph_block(text: String) -> DocumentBlock {
    DocumentBlock::Paragraph {
        block_id: BlockId(uuid::Uuid::nil()),
        text,
    }
}

/// Finite parser budgets.
#[derive(Debug, Clone, Copy)]
pub struct ParseLimits {
    /// Maximum source bytes accepted by this parser.
    pub max_input_bytes: usize,
    /// Maximum DOM nodes accepted after HTML5 recovery.
    pub max_dom_nodes: usize,
}

/// Inputs needed to construct a shared document.
#[derive(Debug, Clone)]
pub struct HtmlDocumentInput<'a> {
    /// Owner of the capture; the document identity is derived from it and the content digest.
    pub owner: UserId,
    /// Final source address.
    pub source_address: DocumentAddress,
    /// Verified raw source artifact.
    pub source_blob: BlobRef,
    /// Encoding named by the transport that delivered the bytes: [`declared_charset`] of the
    /// `Content-Type` header, or `UTF-8` for a DOM that the browser worker serialized.
    pub transport_charset: Option<&'a str>,
    /// HTML source bytes.
    pub bytes: &'a [u8],
}

/// Why HTML could not become Document IR.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DocumentIrError {
    /// Input or recovered DOM exceeded a finite parser budget.
    #[error("HTML parser resource limit exceeded")]
    ResourceLimit,
    /// A service-owned contract value could not be constructed.
    #[error("Document IR identity could not be constructed")]
    InvalidIdentity,
    /// Canonical block serialization failed.
    #[error("Document IR blocks could not be serialized")]
    Serialization(#[from] serde_json::Error),
    /// A newer contract block kind cannot be assembled by this extractor build.
    #[error("Document IR block kind is not supported by this extractor build")]
    UnsupportedBlock,
    /// No candidate met the bounded quality thresholds.
    #[error("HTML candidate quality is below the acceptance threshold")]
    LowQuality {
        /// Rejected candidate decisions retained for diagnostics and persistence.
        candidates: Vec<CandidateDecision>,
    },
}

/// Parses one HTML document and returns shared Document IR.
///
/// # Errors
///
/// Returns [`DocumentIrError`] when the shared contract cannot be constructed.
pub fn from_html(
    input: HtmlDocumentInput<'_>,
    limits: ParseLimits,
) -> Result<HtmlExtraction, DocumentIrError> {
    if input.bytes.len() > limits.max_input_bytes {
        return Err(DocumentIrError::ResourceLimit);
    }
    let source = decode_html(input.bytes, input.transport_charset);
    if source.len() > limits.max_input_bytes {
        return Err(DocumentIrError::ResourceLimit);
    }
    let dom = parse::parse(&source, limits.max_dom_nodes).ok_or(DocumentIrError::ResourceLimit)?;
    if candidate::reads(&dom) > limits.max_dom_nodes.saturating_mul(READS_PER_NODE) {
        return Err(DocumentIrError::ResourceLimit);
    }
    let mut title = None;
    let mut language = None;

    for element in dom.elements() {
        let name = element.name();
        if name == "html" && language.is_none() {
            language = element
                .attr("lang")
                .and_then(|raw| LanguageTag::parse(raw).ok());
        }
        if name == "title" && title.is_none() {
            title = normalized_text(element);
        }
    }

    let candidates = candidate::extract(&dom);
    let mut decisions = candidates
        .iter()
        .map(|candidate| evaluate(candidate, title.as_deref()))
        .collect::<Vec<_>>();
    let selected_strategy = winner(&decisions, true)
        .and_then(|decision| {
            candidates
                .iter()
                .find(|candidate| candidate.strategy.as_str() == decision.strategy)
        })
        .map(|candidate| candidate.strategy);
    let Some(selected_strategy) = selected_strategy else {
        return Err(DocumentIrError::LowQuality {
            candidates: decisions,
        });
    };
    let selected = candidates
        .iter()
        .find(|candidate| candidate.strategy == selected_strategy)
        .ok_or(DocumentIrError::InvalidIdentity)?;
    for decision in &mut decisions {
        decision.selected = decision.strategy == selected_strategy.as_str();
    }
    let blocks = selected.document_blocks();
    let strategy = ExtractionStrategy::parse(selected.strategy.as_str())
        .map_err(|_| DocumentIrError::InvalidIdentity)?;
    let document = assemble_document(
        input.owner,
        input.source_address,
        &input.source_blob,
        &strategy,
        title,
        language,
        blocks,
    )?;
    Ok(HtmlExtraction {
        document,
        candidates: decisions,
    })
}

/// Assembles the shared Document contract from ordered blocks and one strategy.
///
/// The content digest is SHA-256 over the canonical JSON rendering of `blocks` alone, so neither
/// the source address nor the route that delivered the text changes it. The document identity is
/// [`stable_document_id`] of `owner` and that digest, so no caller can mint one. Every block
/// receives provenance naming `strategy` and the verified source artifact. All extraction paths
/// must build their Document through this constructor so identity and evidence stay uniform.
///
/// # Errors
///
/// Returns [`DocumentIrError`] when a service-owned contract value cannot be constructed.
pub fn assemble_document(
    owner: UserId,
    source_address: DocumentAddress,
    source_blob: &BlobRef,
    strategy: &ExtractionStrategy,
    title: Option<String>,
    language: Option<LanguageTag>,
    mut blocks: Vec<DocumentBlock>,
) -> Result<Document, DocumentIrError> {
    let canonical = canonical_block_content(&blocks)?;
    let digest = hex(&Sha256::digest(canonical.as_bytes()));
    let content_digest = ContentDigest {
        algorithm: DigestAlgorithm::Sha256,
        hex: DigestHex::parse(&digest).map_err(|_| DocumentIrError::InvalidIdentity)?,
    };
    assign_block_ids(&mut blocks, &digest)?;
    let provenance = blocks
        .iter()
        .enumerate()
        .map(|(index, _)| {
            Ok(DocumentProvenance {
                block_index: u32::try_from(index).map_err(|_| DocumentIrError::InvalidIdentity)?,
                extraction_strategy: strategy.clone(),
                source_blob: source_blob.clone(),
            })
        })
        .collect::<Result<Vec<_>, DocumentIrError>>()?;
    Ok(Document {
        document_id: stable_document_id(owner, &content_digest),
        source_address,
        content_digest,
        title,
        language,
        blocks,
        provenance,
    })
}

/// Derives the identity of a document from its owner and its content digest.
///
/// The identity is the first 16 bytes of SHA-256 over `"ratatoskr.document.v1\0"`, the owner's
/// UUID bytes and the lowercase hexadecimal content digest, with the version nibble set to 8 and
/// the RFC 4122 variant bits set (the construction `assign_block_ids` uses for blocks). It is a
/// pure function: the same text for the same owner always has the same identity, whatever route
/// delivered it, and another owner or another text has another one (XR-021 CONTRACTS.md R5-02).
#[must_use]
pub fn stable_document_id(owner: UserId, content_digest: &ContentDigest) -> DocumentId {
    let mut material = Sha256::new();
    material.update(b"ratatoskr.document.v1\0");
    material.update(owner.0.as_bytes());
    material.update(content_digest.hex.as_str().as_bytes());
    let digest = material.finalize();
    let mut bytes = [0_u8; 16];
    let (head, _) = digest.split_at(bytes.len());
    bytes.copy_from_slice(head);
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    DocumentId(uuid::Uuid::from_bytes(bytes))
}

#[derive(serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum DigestBlock<'a> {
    Heading {
        level: u8,
        text: &'a str,
    },
    Paragraph {
        text: &'a str,
    },
    List {
        ordered: bool,
        items: &'a [DocumentListItem],
    },
    Code {
        #[serde(skip_serializing_if = "Option::is_none")]
        language: Option<&'a str>,
        text: &'a str,
    },
    Quote {
        text: &'a str,
    },
    Table {
        header: &'a [String],
        rows: &'a [Vec<String>],
    },
}

fn canonical_block_content(blocks: &[DocumentBlock]) -> Result<String, DocumentIrError> {
    let content = blocks
        .iter()
        .map(|block| match block {
            DocumentBlock::Heading { level, text, .. } => Ok(DigestBlock::Heading {
                level: *level,
                text,
            }),
            DocumentBlock::Paragraph { text, .. } => Ok(DigestBlock::Paragraph { text }),
            DocumentBlock::List { ordered, items, .. } => Ok(DigestBlock::List {
                ordered: *ordered,
                items,
            }),
            DocumentBlock::Code { language, text, .. } => Ok(DigestBlock::Code {
                language: language.as_deref(),
                text,
            }),
            DocumentBlock::Quote { text, .. } => Ok(DigestBlock::Quote { text }),
            DocumentBlock::Table { header, rows, .. } => Ok(DigestBlock::Table { header, rows }),
            _ => Err(DocumentIrError::UnsupportedBlock),
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ratatoskr_identifiers::canonical_json(&content)?)
}

fn assign_block_ids(
    blocks: &mut [DocumentBlock],
    content_digest: &str,
) -> Result<(), DocumentIrError> {
    for (index, block) in blocks.iter_mut().enumerate() {
        let mut material = Sha256::new();
        material.update(b"ratatoskr.document-ir.block.v1\\0");
        material.update(content_digest.as_bytes());
        let ordinal = u64::try_from(index).map_err(|_| DocumentIrError::InvalidIdentity)?;
        material.update(ordinal.to_be_bytes());
        let digest = material.finalize();
        let mut bytes = [0_u8; 16];
        bytes.copy_from_slice(digest.get(..16).ok_or(DocumentIrError::InvalidIdentity)?);
        bytes[6] = (bytes[6] & 0x0f) | 0x80;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        let block_id = BlockId(uuid::Uuid::from_bytes(bytes));
        match block {
            DocumentBlock::Heading { block_id: id, .. }
            | DocumentBlock::Paragraph { block_id: id, .. }
            | DocumentBlock::List { block_id: id, .. }
            | DocumentBlock::Code { block_id: id, .. }
            | DocumentBlock::Quote { block_id: id, .. }
            | DocumentBlock::Table { block_id: id, .. } => *id = block_id,
            _ => return Err(DocumentIrError::UnsupportedBlock),
        }
    }
    Ok(())
}

fn evaluate(candidate: &candidate::Candidate, title: Option<&str>) -> CandidateDecision {
    let (metrics, score, accepted, reasons) = score_blocks(
        &candidate.evidence().collect::<Vec<_>>(),
        candidate.link_characters,
        candidate.boilerplate_characters,
        title,
    );
    CandidateDecision {
        strategy: candidate.strategy.as_str().to_owned(),
        blocks: candidate.document_blocks(),
        evaluator_version: "quality_v1",
        metrics,
        score,
        accepted,
        reasons,
        selected: false,
    }
}

/// Scores plain text blocks with the shared deterministic evaluator.
///
/// Non-DOM extraction paths (direct PDF today, rendered DOM later) reuse the same quality
/// components and thresholds as HTML candidates. Extracted plain text carries no link or
/// boilerplate markup, so those exclusions are zero.
#[must_use]
pub fn evaluate_plain_text(
    strategy: &str,
    blocks: &[DocumentBlock],
    title: Option<&str>,
) -> CandidateDecision {
    let (metrics, score, accepted, reasons) =
        score_blocks(&blocks.iter().collect::<Vec<_>>(), 0, 0, title);
    CandidateDecision {
        strategy: strategy.to_owned(),
        blocks: blocks.to_vec(),
        evaluator_version: "quality_v1",
        metrics,
        score,
        accepted,
        reasons,
        selected: false,
    }
}

fn score_blocks(
    blocks: &[&DocumentBlock],
    link_characters: usize,
    boilerplate_characters: usize,
    title: Option<&str>,
) -> (QualityMetrics, u16, bool, Vec<QualityReason>) {
    let text_characters = blocks
        .iter()
        .map(|block| block_text_len(block))
        .sum::<usize>();
    let paragraph_count = blocks
        .iter()
        .filter(|block| matches!(block, DocumentBlock::Paragraph { .. }))
        .count();
    let metrics = QualityMetrics {
        text_characters: u32::try_from(text_characters).unwrap_or(u32::MAX),
        paragraph_count: u16::try_from(paragraph_count).unwrap_or(u16::MAX),
        text_volume: component(text_characters, 300, 300),
        paragraph_distribution: component(paragraph_count, 4, 200),
        non_link_share: share(text_characters, link_characters, 200),
        non_boilerplate_share: share(text_characters, boilerplate_characters, 200),
        title_agreement: u16::from(title_matches(blocks, title)) * 100,
    };
    let score = metrics
        .text_volume
        .saturating_add(metrics.paragraph_distribution)
        .saturating_add(metrics.non_link_share)
        .saturating_add(metrics.non_boilerplate_share)
        .saturating_add(metrics.title_agreement);
    let accepted = text_characters >= 120 && score >= 350;
    let reasons = if accepted {
        vec![QualityReason::Accepted]
    } else {
        let mut reasons = Vec::with_capacity(2);
        if text_characters < 120 {
            reasons.push(QualityReason::TooShort);
        }
        if score < 350 {
            reasons.push(QualityReason::BelowThreshold);
        }
        reasons
    };
    (metrics, score, accepted, reasons)
}

fn winner(decisions: &[CandidateDecision], accepted_only: bool) -> Option<&CandidateDecision> {
    decisions
        .iter()
        .filter(|decision| !accepted_only || decision.accepted)
        .fold(None, |best: Option<&CandidateDecision>, decision| {
            if best.is_none_or(|best| decision.score > best.score) {
                Some(decision)
            } else {
                best
            }
        })
}

fn component(value: usize, full_value: usize, weight: u16) -> u16 {
    let weighted = value.min(full_value).saturating_mul(usize::from(weight)) / full_value;
    u16::try_from(weighted).unwrap_or(weight)
}

fn share(total: usize, excluded: usize, weight: u16) -> u16 {
    if total == 0 {
        return 0;
    }
    let weighted = total
        .saturating_sub(excluded.min(total))
        .saturating_mul(usize::from(weight))
        / total;
    u16::try_from(weighted).unwrap_or(weight)
}

fn title_matches(blocks: &[&DocumentBlock], title: Option<&str>) -> bool {
    title.is_some_and(|title| {
        blocks.iter().any(|block| {
            matches!(block, DocumentBlock::Heading { text, .. } if text.eq_ignore_ascii_case(title))
        })
    })
}

fn block_text_len(block: &DocumentBlock) -> usize {
    match block {
        DocumentBlock::Heading { text, .. }
        | DocumentBlock::Paragraph { text, .. }
        | DocumentBlock::Code { text, .. }
        | DocumentBlock::Quote { text, .. } => text.len(),
        DocumentBlock::List { items, .. } => items.iter().map(|item| item.text.len()).sum(),
        DocumentBlock::Table { header, rows, .. } => header
            .iter()
            .chain(rows.iter().flatten())
            .map(String::len)
            .sum(),
        _ => 0,
    }
}

/// Reduces a provider HTML fragment to whitespace-normalized plain text.
///
/// Legacy provider text fields (Hacker News item bodies) carry inline tags and character
/// entities; the shared HTML DOM parses them once and only text nodes survive. Returns `None`
/// when nothing textual remains, or when the markup is over the limits of a small page.
#[must_use]
pub fn plain_text_fragment(html: &str) -> Option<String> {
    let dom = parse::parse(html, FRAGMENT_NODES)?;
    let body = dom.elements().find(|element| element.name() == "body")?;
    let text = body
        .text()
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ");
    (!text.is_empty()).then_some(text)
}

fn normalized_text(element: Element<'_>) -> Option<String> {
    let text = convert::collapse(&convert::inline_text(element));
    (!text.is_empty()).then_some(text)
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(output, "{byte:02x}");
    }
    output
}
