//! Lists, code, quotes and tables, and the content that fits no kind exactly.

#![allow(
    clippy::expect_used,
    reason = "a helper outside a test function may fail the test at once"
)]

use std::fmt::Write as _;

use extractor_document_ir::{
    DocumentIrError, HtmlDocumentInput, HtmlExtraction, ParseLimits, from_html,
};
use ratatoskr_document_contracts::{Document, DocumentAddress};
use ratatoskr_identifiers::{
    BlobOwner, BlobRef, ContentDigest, DigestAlgorithm, DigestHex, MediaType, UserId,
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

/// Enough prose to pass the quality gate, so that a test shows only the fragment it is about.
const PROSE: &str = "Researchers record water temperature, flow, vegetation, and animal activity at the same locations each month, and the repeated observations reveal stable seasonal patterns that make unusual environmental changes easier to verify.";

fn extract(html: &str) -> Result<HtmlExtraction, DocumentIrError> {
    from_html(
        HtmlDocumentInput {
            owner: UserId::parse("018f0000-0000-7000-8000-000000000100").expect("owner"),
            source_address: DocumentAddress::parse("https://example.com/blocks").expect("address"),
            source_blob: BlobRef {
                owner_service: BlobOwner::parse("ratatoskr-extractor").expect("service"),
                digest: ContentDigest {
                    algorithm: DigestAlgorithm::Sha256,
                    hex: DigestHex::parse(&"a".repeat(64)).expect("digest"),
                },
                media_type: MediaType::parse("text/html").expect("media type"),
                length_bytes: 1,
            },
            transport_charset: None,
            bytes: html.as_bytes(),
        },
        ParseLimits {
            max_input_bytes: 8 << 20,
            max_dom_nodes: 250_000,
        },
    )
}

fn document(html: &str) -> Document {
    extract(html).expect("the page passes the gate").document
}

/// The blocks as the wire has them, without their identifiers.
fn wire(document: &Document) -> Vec<Value> {
    document
        .validate()
        .expect("the contract accepts the blocks");
    document
        .blocks
        .iter()
        .map(|block| {
            let mut value = serde_json::to_value(block).expect("a block serializes");
            let id = value
                .as_object_mut()
                .and_then(|fields| fields.remove("block_id"));
            assert!(id.is_some_and(|id| id != json!(uuid::Uuid::nil())));
            value
        })
        .collect()
}

/// Converts one fragment of an article.
fn article(fragment: &str) -> Vec<Value> {
    let mut blocks = wire(&document(&format!(
        "<html><body><article><p>{PROSE}</p>{fragment}</article></body></html>"
    )));
    assert_eq!(blocks.remove(0), paragraph(PROSE));
    blocks
}

fn paragraph(text: &str) -> Value {
    json!({"kind": "paragraph", "text": text})
}

fn heading(level: u8, text: &str) -> Value {
    json!({"kind": "heading", "level": level, "text": text})
}

fn quote(text: &str) -> Value {
    json!({"kind": "quote", "text": text})
}

fn code(text: &str) -> Value {
    json!({"kind": "code", "text": text})
}

fn list(ordered: bool, items: &[(u8, &str)]) -> Value {
    let items = items
        .iter()
        .map(|(depth, text)| json!({"depth": depth, "text": text}))
        .collect::<Vec<_>>();
    json!({"kind": "list", "ordered": ordered, "items": items})
}

fn table(header: &[&str], rows: &[&[&str]]) -> Value {
    json!({"kind": "table", "header": header, "rows": rows})
}

#[test]
fn a_list_keeps_its_items_and_their_depth() {
    assert_eq!(
        article(
            "<ul><li>One <b>bold</b>.</li><li><p>Two</p><p>more</p>\
             <ol><li>Inner<ul><li>Deep</li></ul></li></ol></li><li>Three</li></ul>\
             <ol><li>First</li><li>Second</li></ol>"
        ),
        [
            list(
                false,
                &[
                    (0, "One bold."),
                    (0, "Two more"),
                    (1, "Inner"),
                    (2, "Deep"),
                    (0, "Three")
                ]
            ),
            list(true, &[(0, "First"), (0, "Second")]),
        ]
    );
}

#[test]
fn a_list_directly_inside_a_list_is_one_level_deeper() {
    assert_eq!(
        article("<ul><li>A</li><ul><li>B</li></ul><li>C</li></ul>"),
        [list(false, &[(0, "A"), (1, "B"), (0, "C")])]
    );
}

#[test]
fn text_after_an_inner_list_belongs_to_its_item() {
    assert_eq!(
        article("<ul><li>A<ul><li>B</li></ul>tail</li></ul>"),
        [list(false, &[(0, "A tail"), (1, "B")])]
    );
}

#[test]
fn code_keeps_its_whitespace_and_its_declared_language() {
    assert_eq!(
        article(
            "<pre><code class=\"hljs language-Rust\">fn main() {\n\t<span>run</span>();\n\n}\n</code></pre>\
             <pre class=lang-sh>ls  -l<br>pwd</pre><pre data-lang=\"c++\">x</pre><pre>  plain</pre>\
             <pre><div>one</div><div>two</div></pre><pre>\n \n</pre>"
        ),
        [
            json!({"kind": "code", "language": "Rust", "text": "fn main() {\n\trun();\n\n}\n"}),
            json!({"kind": "code", "language": "sh", "text": "ls  -l\npwd"}),
            json!({"kind": "code", "language": "c++", "text": "x"}),
            code("  plain"),
            code("one\ntwo"),
        ]
    );
}

#[test]
fn inline_code_stays_in_its_sentence() {
    assert_eq!(
        article("<div>Run <code>cargo test</code>, then read.</div>"),
        [paragraph("Run cargo test, then read.")]
    );
}

#[test]
fn a_quote_keeps_one_line_for_each_paragraph() {
    assert_eq!(
        article("<blockquote><p>First.</p><p>Second.</p><footer>A. Raven</footer></blockquote>"),
        [quote("First.\nSecond.\nA. Raven")]
    );
}

#[test]
fn a_list_and_a_quote_inside_a_quote_become_its_lines() {
    assert_eq!(
        article(
            "<blockquote>Said:<ul><li>one</li><li>two</li></ul>\
             <blockquote>earlier</blockquote>end</blockquote>"
        ),
        [quote("Said:\none\ntwo\nearlier\nend")]
    );
}

#[test]
fn code_inside_a_quote_splits_the_quote() {
    assert_eq!(
        article("<blockquote>before<pre>a  b</pre>after</blockquote>"),
        [quote("before"), code("a  b"), quote("after")]
    );
}

#[test]
fn a_block_inside_a_list_item_splits_the_list() {
    assert_eq!(
        article(
            "<ol><li>Install</li><li>Run:<pre>make  all</pre>and wait</li>\
             <li>Read<ul><li>this<blockquote>said</blockquote></li><li>that</li></ul></li></ol>"
        ),
        [
            list(true, &[(0, "Install"), (0, "Run:")]),
            code("make  all"),
            paragraph("and wait"),
            list(true, &[(0, "Read"), (1, "this")]),
            quote("said"),
            list(true, &[(1, "that")]),
        ]
    );
}

#[test]
fn headings_inside_list_items_stay_headings() {
    assert_eq!(
        article("<ul><li><h3>Card</h3><p>Body</p></li></ul>"),
        [
            json!({"kind": "heading", "level": 3, "text": "Card"}),
            paragraph("Body")
        ]
    );
}

#[test]
fn a_definition_list_is_a_list_with_the_definitions_one_level_deeper() {
    assert_eq!(
        article(
            "<dl><dt>IR</dt><dd>Document form</dd><dt>DOM</dt><dd>Tree<ul><li>nodes</li></ul></dd></dl>"
        ),
        [list(
            false,
            &[
                (0, "IR"),
                (1, "Document form"),
                (0, "DOM"),
                (1, "Tree"),
                (2, "nodes")
            ]
        )]
    );
}

#[test]
fn a_table_has_a_header_and_rows_of_one_width() {
    assert_eq!(
        article(
            "<table><thead><tr><th>Name</th><th>Size</th></tr></thead>\
             <tbody><tr><td>a <i>b</i></td><td><p>1</p></td></tr><tr><td>short</td></tr></tbody></table>\
             <table><tr><th>K</th><th>V</th></tr><tr><th>k</th><td>v</td></tr></table>\
             <table><tr><td>1</td><td>2</td></tr></table>"
        ),
        [
            table(&["Name", "Size"], &[&["a b", "1"], &["short", ""]]),
            table(&["K", "V"], &[&["k", "v"]]),
            table(&[], &[&["1", "2"]]),
        ]
    );
}

#[test]
fn a_spanned_cell_has_its_text_once_and_the_columns_stay_aligned() {
    assert_eq!(
        article(
            "<table><tr><th colspan=2>Pair</th><th>C</th></tr>\
             <tr><td rowspan=2>r</td><td>1</td><td>2</td></tr><tr><td>3</td><td>4</td></tr>\
             <tr><td colspan=100>all</td></tr></table>"
        ),
        [table(
            &["Pair", "", "C"],
            &[&["r", "1", "2"], &["", "3", "4"], &["all", "", ""]]
        )]
    );
}

#[test]
fn a_caption_is_a_paragraph_before_its_table() {
    assert_eq!(
        article("<table><caption>Sizes</caption><tr><td>a</td><td>1</td></tr></table>"),
        [paragraph("Sizes"), table(&[], &[&["a", "1"]])]
    );
}

#[test]
fn a_list_inside_a_cell_becomes_the_text_of_the_cell() {
    assert_eq!(
        article("<table><tr><td>x</td><td><ul><li>one</li><li>two</li></ul></td></tr></table>"),
        [table(&[], &[&["x", "one two"]])]
    );
}

#[test]
fn a_table_that_only_arranges_the_page_is_dissolved() {
    // An outer table around a nested one, a table of one column, and one that says so itself.
    assert_eq!(
        article(
            "<table><tr><td>Side</td><td><p>Main</p><table><tr><td>a</td><td>1</td></tr></table></td></tr></table>\
             <table><tr><td>Only</td></tr><tr><td>column</td></tr></table>\
             <table role=presentation><tr><td>l</td><td>r</td></tr></table>\
             <table><tr><td>1<br>2</td><td><pre>x  y</pre></td></tr></table>"
        ),
        [
            paragraph("Side"),
            paragraph("Main"),
            table(&[], &[&["a", "1"]]),
            paragraph("Only"),
            paragraph("column"),
            paragraph("l"),
            paragraph("r"),
            paragraph("1 2"),
            code("x  y"),
        ]
    );
}

#[test]
fn a_table_whose_spans_would_explode_is_dissolved() {
    let row = "<tr><td colspan=1000>x</td><td>y</td></tr>".repeat(1_000);
    let blocks = article(&format!("<table>{row}</table>"));
    assert_eq!(blocks.len(), 2_000);
    assert_eq!(blocks[..2], [paragraph("x"), paragraph("y")]);
}

#[test]
fn text_outside_every_block_element_becomes_paragraphs() {
    assert_eq!(
        article(
            "<div>Loose <a href=/x>link</a>.<br>Same.<br><br>Next<div>inner</div>rest</div>\
             <figure><img alt=\"not text\"><figcaption>A caption</figcaption></figure>\
             <details><summary>More</summary>hidden part</details><address>Street</address>"
        ),
        [
            paragraph("Loose link. Same."),
            paragraph("Next"),
            paragraph("inner"),
            paragraph("rest"),
            paragraph("A caption"),
            paragraph("More"),
            paragraph("hidden part"),
            paragraph("Street"),
        ]
    );
}

#[test]
fn controls_and_scripts_are_not_text_of_the_article() {
    assert_eq!(
        article(
            "<script>var a;</script><style>p{}</style><button>Share</button><noscript>on</noscript>\
             <select><option>1</select><textarea>t</textarea><div hidden>h</div><svg><text>s</text></svg>\
             <template><div>t</div></template><nav><ul><li>Contents</li></ul></nav><div>kept</div>"
        ),
        [paragraph("kept")]
    );
}

#[test]
fn page_chrome_outside_the_article_adds_no_new_blocks() {
    let page = document(&format!(
        "<html><body><header><ul><li>Menu</li></ul></header><nav><ul><li>Home</li></ul></nav>\
         <div><h1>Notes</h1><p>{PROSE}</p><ul><li>kept</li></ul></div>\
         <aside><ul><li>Related</li></ul></aside><footer>Copyright<p>Terms</p></footer></body></html>"
    ));
    assert_eq!(
        wire(&page),
        [
            json!({"kind": "heading", "level": 1, "text": "Notes"}),
            paragraph(PROSE),
            list(false, &[(0, "kept")]),
        ]
    );
}

#[test]
fn the_header_and_the_aside_of_an_article_are_part_of_it() {
    assert_eq!(
        article("<header>By A. Raven</header><aside><ul><li>Note</li></ul></aside>"),
        [paragraph("By A. Raven"), list(false, &[(0, "Note")])]
    );
}

#[test]
fn loose_text_alone_never_makes_a_page_acceptable() {
    // A wall of text in `div` elements is what a challenge page or a script shell looks like.
    let page = format!("<html><body><div>{PROSE}</div><div>{PROSE}</div></body></html>");
    assert!(matches!(
        extract(&page),
        Err(DocumentIrError::LowQuality { candidates })
            if candidates.iter().all(|candidate| candidate.metrics.text_characters == 0)
    ));
}

#[test]
fn a_page_of_code_and_lists_is_acceptable() {
    let page = format!(
        "<html><body><article><pre>{PROSE}</pre><ul><li>{PROSE}</li></ul></article></body></html>"
    );
    assert_eq!(
        wire(&document(&page)),
        [code(PROSE), list(false, &[(0, PROSE)])]
    );
}

#[test]
fn the_digest_covers_the_new_kinds_as_the_contract_defines_it() {
    let page = document(&format!(
        "<article><p>{PROSE}</p><ul><li>a</li></ul><pre class=language-c>x</pre><pre>y</pre>\
         <blockquote>q</blockquote><table><tr><th>h</th><th>i</th></tr><tr><td>1</td><td>2</td></tr></table></article>"
    ));
    // The canonical JSON has one field on each line, so this leaves exactly the identifiers out.
    let canonical = ratatoskr_identifiers::canonical_json(&page.blocks)
        .expect("canonical JSON")
        .split_inclusive('\n')
        .filter(|line| !line.contains("\"block_id\""))
        .collect::<String>();
    let mut digest = String::new();
    for byte in Sha256::digest(canonical.as_bytes()) {
        write!(digest, "{byte:02x}").expect("a string takes every write");
    }
    assert_eq!(page.content_digest.hex.as_str(), digest);
}

#[test]
fn a_table_that_quirks_mode_leaves_inside_a_paragraph_is_still_a_table() {
    // Without a doctype, the parser does not close `p` before `table`.
    assert_eq!(
        article("<p>Before<table><tr><td>a</td><td>1</td></tr></table>after</p>"),
        [
            paragraph("Before"),
            table(&[], &[&["a", "1"]]),
            paragraph("after")
        ]
    );
}

#[test]
fn a_table_that_asks_for_too_many_cells_keeps_only_its_text() {
    let page = format!(
        "<table><tr><td rowspan=65534 colspan=1000>a</td></tr>{}</table>",
        "<tr><td>b</td></tr>".repeat(20_000)
    );
    let blocks = article(&page);
    assert_eq!(blocks.len(), 20_001);
    assert_eq!(blocks[..2], [paragraph("a"), paragraph("b")]);
}

#[test]
fn every_word_of_an_article_is_in_its_blocks_exactly_once() {
    // Each `@` becomes a word of its own.
    let template = "@<div>@ <span>@</span><p>@ <em>@</em></p>@</div>\
        <figure><img alt=skipped><figcaption>@</figcaption></figure>\
        <ul>@<li>@<p>@</p><ol><li>@</li>@</ol>@</li><li>@<pre>@\n@</pre>@<ul><li>@</li></ul>@</li></ul>\
        <dl><dt>@</dt><dd>@<p>@</p></dd></dl>\
        <blockquote>@<p>@</p><ul><li>@</li></ul><blockquote>@</blockquote><pre>@</pre><h3>@</h3>\
        <table><tr><td>@</td><td>@</td></tr></table><cite>@</cite></blockquote>\
        <ul><li>@<blockquote>@</blockquote>@<table><tr><td>@</td><td>@</td></tr></table>@</li></ul>\
        <table><caption>@</caption><tr><th>@</th><th>@</th></tr><tr><td colspan=2>@</td></tr>\
        <tr><td rowspan=0>@</td><td><ul><li>@</li></ul></td></tr><tr><td>@</td></tr></table>\
        <table><tr><td>@</td><td><h2>@</h2>@<table><tr><td>@</td><td>@</td></tr></table></td></tr></table>\
        <details><summary>@</summary>@</details><aside>@</aside><header>@</header>@<br><br>@<br>@<hr>@";
    let mut fragment = String::new();
    let mut words = Vec::new();
    for (index, part) in template.split('@').enumerate() {
        if index > 0 {
            let word = format!("w{index:03}");
            fragment.push_str(&word);
            words.push(word);
        }
        fragment.push_str(part);
    }

    let blocks = Value::from(article(&fragment))
        .to_string()
        .replace("\\n", " ");
    let mut found = blocks
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|word| {
            word.strip_prefix('w')
                .is_some_and(|digits| digits.parse::<u8>().is_ok())
        })
        .collect::<Vec<_>>();
    found.sort_unstable();
    assert_eq!(found, words);
}

#[test]
fn an_inline_element_does_not_split_a_word_or_a_sentence() {
    assert_eq!(
        article(
            "<h2>Ri<em>ver</em>s, <b>all</b></h2><p>A <b>wor</b>ld<i>.</i> One<br>two\u{a0}<a href=/x>li<wbr>nk</a>.</p>"
        ),
        [
            heading(2, "Rivers, all"),
            paragraph("A world. One two link.")
        ]
    );
}

#[test]
fn a_script_or_a_control_inside_a_paragraph_is_not_its_text() {
    assert_eq!(
        article("<p>Before<script>track()</script> <button>Copy</button>after</p>"),
        [paragraph("Before after")]
    );
}

#[test]
fn a_heading_that_the_source_does_not_close_ends_where_other_content_starts() {
    let tail = "<p>One<p>Two<ul><li>x</li></ul><pre>a  b</pre>end";
    let rest = [
        paragraph("One"),
        paragraph("Two"),
        list(false, &[(0, "x")]),
        code("a  b"),
        paragraph("end"),
    ];
    let mut expected = vec![heading(2, "A story")];
    expected.extend(rest.clone());
    assert_eq!(article(&format!("<h2>A <i>story</i>{tail}")), expected);

    // Without text of its own, the heading is the first text inside it.
    assert_eq!(
        article("<h2><p>Title</p></h2><h3><div>The</div><div>end</div></h3>"),
        [heading(2, "Title"), heading(3, "The end")]
    );
    assert_eq!(
        article(&format!("<h2>{tail}")),
        [&[heading(2, "One")], &rest[1..]].concat()
    );
    assert_eq!(
        article("<h2><script>track()</script><p>Title</p></h2>"),
        [heading(2, "Title")]
    );
    assert_eq!(
        article("<h2><pre>a</pre>tail</h2>"),
        [code("a"), paragraph("tail")]
    );
    assert_eq!(
        article("<ul><li>a<h2>b<p>c</p></h2>d</li></ul><nav><h2>n<p>m</p></h2></nav>"),
        [
            list(false, &[(0, "a")]),
            heading(2, "b"),
            paragraph("c"),
            paragraph("d"),
            heading(2, "n"),
            paragraph("m")
        ]
    );
}

#[test]
fn deep_nesting_is_converted_without_recursion() {
    let depth = 2_000;
    let page = format!(
        "<article><p>{PROSE}</p>{}deep{}</article>",
        "<ul><li>".repeat(depth),
        "</li></ul>".repeat(depth)
    );
    let blocks = wire(&document(&page));
    assert_eq!(blocks[1], list(false, &[(255, "deep")]));
}
