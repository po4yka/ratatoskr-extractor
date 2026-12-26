//! The other representations that a web page names, for a caller that looks for its feeds.

use crate::{DocumentIrError, ParseLimits, parse};

/// The `<link rel="alternate">` elements of a page as they are written.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlternateLinks {
    /// The `href` of the first `<base>`.
    pub base: Option<String>,
    /// Links in document order. Each has an address and a type.
    pub links: Vec<AlternateLink>,
}

/// One `<link rel="alternate">` element. Nothing in it was checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlternateLink {
    /// The address, which can be relative.
    pub href: String,
    /// The declared media type with its parameters.
    pub media_type: String,
    /// The declared title.
    pub title: Option<String>,
}

/// Parses a page and returns the alternate links that declare a type.
///
/// # Errors
///
/// Returns [`DocumentIrError::ResourceLimit`] when the page is over a limit.
pub fn alternate_links(
    source: &str,
    limits: ParseLimits,
) -> Result<AlternateLinks, DocumentIrError> {
    if source.len() > limits.max_input_bytes {
        return Err(DocumentIrError::ResourceLimit);
    }
    let dom = parse::parse(source, limits.max_dom_nodes).ok_or(DocumentIrError::ResourceLimit)?;
    let mut found = AlternateLinks::default();
    for element in dom.elements() {
        match element.name() {
            "base" if found.base.is_none() => {
                found.base = element.attr("href").map(str::to_owned);
            }
            "link" => {
                let alternate = element.attr("rel").is_some_and(|relations| {
                    relations
                        .split_ascii_whitespace()
                        .any(|relation| relation.eq_ignore_ascii_case("alternate"))
                });
                if let (true, Some(href), Some(media_type)) =
                    (alternate, element.attr("href"), element.attr("type"))
                {
                    found.links.push(AlternateLink {
                        href: href.to_owned(),
                        media_type: media_type.to_owned(),
                        title: element.attr("title").map(str::to_owned),
                    });
                }
            }
            _ => {}
        }
    }
    Ok(found)
}
