# HTML to Document IR

How verified HTML bytes become the shared Document IR of `ratatoskr-contracts`.

- The bytes are parsed once by an HTML5 parser. Every candidate is built from that one DOM, and only the selected candidate becomes a document.
- Headings (levels 1 to 6) and paragraphs keep their reading order, with whitespace collapsed. The title comes from `<title>`, the language from the `lang` attribute of `<html>`.
- Input above `parser.max_input_bytes` (50 MiB) or above `parser.max_dom_nodes` (250000) fails before any document or derived artifact exists.
- Every block has provenance: its index, the winning strategy and the `BlobRef` of the source bytes.
- The content digest is the SHA-256 of the canonical JSON of the ordered blocks alone. The address and the route do not change it. Block ids are derived from the digest and the position.
- The same bytes, malformed HTML included, always give the same blocks, provenance and digest.

Tests: `crates/document-ir/tests/html.rs`, `crates/document-ir/tests/limits.rs`, `crates/document-ir/tests/plain_text.rs`.
