# HTML to Document IR

How verified HTML bytes become the shared Document IR of `ratatoskr-contracts`.

- The bytes are parsed once by an HTML5 parser. Every candidate is built from that one DOM, and only the selected candidate becomes a document.
- The text is decoded as the section below says, before the parse.
- The block kinds are heading (levels 1 to 6), paragraph, list, code, quote and table. Blocks keep their reading order. Whitespace is collapsed, except in code. The title comes from `<title>`, the language from the `lang` attribute of `<html>`.
- Input above `parser.max_input_bytes` (50 MiB) or above `parser.max_dom_nodes` (250000) fails before any document or derived artifact exists. The byte limit applies to the stored bytes and again to the text decoded from them. The elements may have eight attributes for each allowed node.
- These limits are checked after every tag during the parse, so a page over a limit never has its whole tree in memory.
- The work is limited too, because a small page can ask for a time that grows with the square of its size, and nothing can cancel a parse. The parser may take 400 steps for each allowed node: a comparison of two attributes of one tag, or a look at one open element. The strategies may read 40 nodes for each allowed node: a node counts once for each container around it, and more under links, page chrome, headings, paragraphs and tables. A page above either limit fails like a page with too many nodes. The steps are counted, not timed, so the same page always gives the same answer.
- Every block has provenance: its index, the winning strategy and the `BlobRef` of the source bytes.
- The content digest is the SHA-256 of the canonical JSON of the ordered blocks alone. The address and the route do not change it. Block ids are derived from the digest and the position.
- A page that is captured again after a change of the parser version can give other blocks, and then it has another content digest and another document id. That is a new document beside the old one; the extractor neither replaces nor deletes the old one. When the blocks are equal, the id is equal too, whatever the version. Nothing is captured again on its own.
- The same bytes and the same encoding from the transport, malformed HTML included, always give the same blocks, provenance and digest.

## Which element gives which block

| Source | Block |
|---|---|
| `h1` to `h6`, `p` | heading, paragraph; an inline element gives its text and never splits a word, and `br` is a space |
| `ul`, `menu`, `ol` | one list; an item of an inner list has the depth of its outer item plus one, up to 255; `ordered` is that of the outermost list |
| `dl` | an unordered list; a `dd` is one level deeper than its `dt` |
| `pre` | code with the whitespace of the source; `br` and block elements inside it start a line; the language is the declared `language-*` or `lang-*` class, or `data-lang` or `data-language` |
| `blockquote` | one quote, with one line for each paragraph, heading, list item and inner quote |
| data `table` | an optional caption paragraph, then one table |

A table is a data table when it has at least two columns with text, does not declare `role="presentation"` or `role="none"`, holds no table, code, quote or heading, has no cell with two paragraphs, and needs at most 65536 cells. The first row is the header when it is in `thead` or has only `th` cells. The text of a spanned cell is in its first place, and its other places are empty. Short rows are padded with empty strings. Empty rows and empty columns at the end are left out.

## Content that fits no kind

No text of the article is dropped. It changes its form:

- Text outside every element of the table above, for example directly in a `div` or a `figcaption`, becomes a paragraph. It ends at the next block element, or at two `br` in a row. This is loose text, and `html-candidate-selection.md` says why it does not count for quality.
- Any other table is a layout table. It is dissolved, and its cells are read as if they were `div` elements.
- A list in a table cell becomes the text of the cell. A list in a quote becomes lines.
- Code, a data table, a quote or a heading inside a list item ends the list. The rest of the item becomes paragraphs, and the next item starts another list with the same depth. Code or a data table inside a quote splits the quote in the same way.
- Text after an inner list goes to the end of the outer item, before the inner items.
- A heading that the source did not close ends where a paragraph, a list, code, a quote, a table or another heading starts. When it has no text before that, the first text inside it is the heading.

These things are not in the document: list numbers, the order kind of an inner list, spans, links, emphasis, and images with their `alt` text. They stay in the raw blob.

These parts of a page give only their headings and paragraphs, never the other kinds or loose text: `nav`; `aside`, `footer` and `header` outside `article` and `main`; elements with the `hidden` attribute; and `head`, `script`, `style`, `noscript`, `template`, `iframe`, `svg`, `button`, `select` and `textarea`. Inside a paragraph or a heading, the text of such an element is left out.

Tests: `crates/document-ir/tests/blocks.rs`, `crates/document-ir/tests/html.rs`, `crates/document-ir/tests/limits.rs`, `crates/document-ir/tests/plain_text.rs`.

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
