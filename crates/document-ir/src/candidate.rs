use ratatoskr_document_contracts::DocumentBlock;

use crate::convert::{Converted, blocks};
use crate::dom::{Edge, Element, HtmlDom};
use crate::{block_text_len, normalized_text};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Strategy {
    Semantic,
    Readability,
    Density,
}

impl Strategy {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Semantic => "semantic",
            Self::Readability => "readability",
            Self::Density => "density",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Candidate {
    pub(crate) strategy: Strategy,
    pub(crate) blocks: Vec<Converted>,
    pub(crate) link_characters: usize,
    pub(crate) boilerplate_characters: usize,
}

impl Candidate {
    /// The blocks that count for quality: all except loose text.
    pub(crate) fn evidence(&self) -> impl Iterator<Item = &DocumentBlock> {
        evidence(&self.blocks)
    }

    pub(crate) fn document_blocks(&self) -> Vec<DocumentBlock> {
        self.blocks
            .iter()
            .map(|converted| converted.block.clone())
            .collect()
    }
}

fn evidence(blocks: &[Converted]) -> impl Iterator<Item = &DocumentBlock> {
    blocks
        .iter()
        .filter(|converted| !converted.loose)
        .map(|converted| &converted.block)
}

pub(crate) fn extract(dom: &HtmlDom) -> [Candidate; 3] {
    [semantic(dom), readability(dom), density(dom)]
}

/// How many times the strategies read the nodes of `dom`, all together and at most.
///
/// Each container is a candidate, so a node is read once for each container around it. Inside one
/// container, page chrome and links are read again to measure them, and headings, paragraphs and
/// tables are read for each element of these kinds around the node.
pub(crate) fn reads(dom: &HtmlDom) -> usize {
    let mut around = [0_usize; 4];
    let mut reads = 0_usize;
    for edge in dom.edges() {
        match edge {
            Edge::Open(name) => {
                for (count, holds) in around.iter_mut().zip(reader(name)) {
                    *count += usize::from(holds);
                }
                let [containers, chrome, blocks, links] = around;
                let once = (chrome + 1).saturating_mul(blocks + 1);
                reads = reads.saturating_add(containers.saturating_mul(once + links));
            }
            Edge::Close(name) => {
                for (count, holds) in around.iter_mut().zip(reader(name)) {
                    *count -= usize::from(holds);
                }
            }
        }
    }
    reads
}

/// Whether an element is a container, page chrome, read as one block, or a link.
fn reader(name: &str) -> [bool; 4] {
    [
        is_container(name),
        is_chrome(name),
        matches!(
            name,
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "p" | "table"
        ),
        name == "a",
    ]
}

fn is_container(name: &str) -> bool {
    matches!(
        name,
        "article" | "main" | "section" | "div" | "body" | "html"
    )
}

fn is_chrome(name: &str) -> bool {
    matches!(name, "aside" | "footer" | "form" | "header" | "nav")
}

fn semantic(dom: &HtmlDom) -> Candidate {
    let root = ["article", "main"].into_iter().find_map(|name| {
        dom.elements()
            .filter(|element| element.name() == name)
            .find(|element| evidence(&blocks(*element)).next().is_some())
    });
    root.map_or_else(
        || empty(Strategy::Semantic),
        |root| candidate(Strategy::Semantic, root),
    )
}

fn readability(dom: &HtmlDom) -> Candidate {
    best_container(dom, Strategy::Readability, |text, _elements| text)
}

fn density(dom: &HtmlDom) -> Candidate {
    best_container(dom, Strategy::Density, |text, elements| {
        text.saturating_mul(1_000) / elements.max(1)
    })
}

fn best_container(
    dom: &HtmlDom,
    strategy: Strategy,
    score: impl Fn(usize, usize) -> usize,
) -> Candidate {
    dom.elements()
        .filter(|element| is_container(element.name()))
        .map(|element| {
            let candidate = candidate(strategy, element);
            let text = candidate
                .evidence()
                .map(block_text_len)
                .sum::<usize>()
                .saturating_sub(candidate.link_characters)
                .saturating_sub(candidate.boilerplate_characters);
            // `quality_v1` counts the container itself twice.
            let elements = element.elements().count() + 1;
            (score(text, elements), candidate)
        })
        .max_by_key(|(score, _candidate)| *score)
        .map_or_else(|| empty(strategy), |(_score, candidate)| candidate)
}

fn candidate(strategy: Strategy, root: Element<'_>) -> Candidate {
    Candidate {
        strategy,
        blocks: blocks(root),
        link_characters: root
            .elements()
            .filter(|element| element.name() == "a")
            .filter_map(normalized_text)
            .map(|text| text.len())
            .sum(),
        boilerplate_characters: root
            .elements()
            .filter(|element| is_chrome(element.name()))
            .flat_map(blocks)
            .filter(|converted| !converted.loose)
            .map(|converted| block_text_len(&converted.block))
            .sum(),
    }
}

fn empty(strategy: Strategy) -> Candidate {
    Candidate {
        strategy,
        blocks: Vec::new(),
        link_characters: 0,
        boilerplate_characters: 0,
    }
}
