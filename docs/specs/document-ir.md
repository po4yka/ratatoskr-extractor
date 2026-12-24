# HTML to Document IR

How verified HTML bytes become the shared Document IR of `ratatoskr-contracts`.

- The bytes are parsed once by an HTML5 parser. Every candidate is built from that one DOM, and only the selected candidate becomes a document.
- The text is decoded as the section below says, before the parse.
- Headings (levels 1 to 6) and paragraphs keep their reading order, with whitespace collapsed. The title comes from `<title>`, the language from the `lang` attribute of `<html>`.
- Input above `parser.max_input_bytes` (50 MiB) or above `parser.max_dom_nodes` (250000) fails before any document or derived artifact exists. The byte limit applies to the stored bytes and again to the text decoded from them. The elements may have eight attributes for each allowed node.
- These limits are checked after every tag during the parse, so a page over a limit never has its whole tree in memory.
- The work is limited too, because a small page can ask for a time that grows with the square of its size, and nothing can cancel a parse. The parser may take 400 steps for each allowed node: a comparison of two attributes of one tag, or a look at one open element. The strategies may read 40 nodes for each allowed node: a node counts once for each container around it, and more under links, page chrome, headings, paragraphs and tables. A page above either limit fails like a page with too many nodes. The steps are counted, not timed, so the same page always gives the same answer.
- Every block has provenance: its index, the winning strategy and the `BlobRef` of the source bytes.
- The content digest is the SHA-256 of the canonical JSON of the ordered blocks alone. The address and the route do not change it. Block ids are derived from the digest and the position.
- The same bytes and the same encoding from the transport, malformed HTML included, always give the same blocks, provenance and digest.

Tests: `crates/document-ir/tests/html.rs`, `crates/document-ir/tests/limits.rs`, `crates/document-ir/tests/plain_text.rs`.

## Character encoding

The order is that of the HTML Standard. The first of these that exists decides:

1. A byte order mark: UTF-8, UTF-16LE or UTF-16BE. The mark is not part of the text.
2. The `charset` parameter of the `Content-Type` header. A label that names no known encoding counts as absent.
3. A `<meta charset>` or `<meta http-equiv="Content-Type" content="...; charset=...">` element. It is searched in the raw bytes before `<body>`, in the first 64 KiB. Comments and the content of `script`, `style` and `title` do not count. A UTF-16 label means UTF-8 here.
4. The fallback, which looks at the bytes. The page is UTF-8 when it has at least as many well-formed multi-byte characters as damaged sequences. Otherwise it is windows-1251 when most bytes from 0xC0 on stand in runs of three or more and most of them are 0xE0 or higher, as in Russian words in small letters. Otherwise it is windows-1252. No other encoding is guessed: an undeclared page in koi8-r, windows-1250 or a Greek, Hebrew or Asian encoding stays unreadable, and so does a windows-1251 page mostly in capital letters.

- Labels and decoders are those of the Encoding Standard, so `latin1` means windows-1252. A sequence that the encoding cannot read becomes U+FFFD, and the page does not fail for it.
- A DOM from the browser worker is always read as UTF-8, because the worker serializes it so, whatever its `<meta>` element says.
- The encoding that the header named is stored in `extractor.fetches.declared_charset`, because the stored bytes alone do not hold it.
- The YouTube watch page is decoded in the same way. Provider JSON and timed text must be UTF-8; other bytes are a parse failure.

Tests: `crates/document-ir/tests/charset.rs`, `services/extractor/tests/page_charset.rs`, `services/extractor/tests/render_escalation.rs`, and the corpus case `html-windows-1251`.
