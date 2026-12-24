//! Conversion of one DOM container into Document IR blocks, in reading order.
//!
//! The walk keeps its own stack, because the depth of the input is hostile. No text of the container
//! is dropped, except for the elements that [`Role::of`] and [`is_page_chrome`] name.

use ratatoskr_document_contracts::{DocumentBlock, DocumentListItem};
use ratatoskr_identifiers::BlockId;

use crate::dom::{Child, Element};
use crate::table::{self, DataTable};
use crate::{heading_block, normalized_text, paragraph_block};

/// One block and whether its text stood outside every element that marks content.
///
/// Such loose text is in the document, but it does not speak for the page: a challenge page or a
/// script shell has it too, so the quality decision ignores it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Converted {
    pub(crate) block: DocumentBlock,
    pub(crate) loose: bool,
}

/// Converts `root` and everything inside it.
pub(crate) fn blocks(root: Element<'_>) -> Vec<Converted> {
    let mut converter = Converter::new(root);
    let mut steps = vec![Step::Enter(Child::Element(root))];
    while let Some(step) = steps.pop() {
        match step {
            Step::Enter(Child::Text(text)) => converter.push_text(text),
            Step::Enter(Child::Element(element)) => {
                if let Some(leave) = converter.enter(element) {
                    steps.push(Step::Leave(leave));
                    let first = steps.len();
                    steps.extend(element.children().map(Step::Enter));
                    if let Some(children) = steps.get_mut(first..) {
                        children.reverse();
                    }
                }
            }
            Step::Leave(leave) => converter.leave(leave),
        }
    }
    converter.finish()
}

enum Step<'a> {
    Enter(Child<'a>),
    Leave(Leave),
}

/// What ends when the children of an element are done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Leave {
    Inline,
    Boundary,
    Limited,
    Heading,
    Paragraph,
    Article,
    List,
    Item,
    Quote,
}

/// How the walk treats an element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Heading(u8),
    Paragraph,
    Code,
    Quote,
    Table,
    List {
        ordered: bool,
    },
    Item {
        deeper: u8,
    },
    LineBreak,
    /// Holds no article text; only a heading or a paragraph inside it counts.
    Limited,
    /// Starts and ends a run of loose text.
    Boundary,
    Inline,
}

impl Role {
    fn of(element: Element<'_>) -> Self {
        match element.name() {
            "h1" => Self::Heading(1),
            "h2" => Self::Heading(2),
            "h3" => Self::Heading(3),
            "h4" => Self::Heading(4),
            "h5" => Self::Heading(5),
            "h6" => Self::Heading(6),
            "p" => Self::Paragraph,
            "br" => Self::LineBreak,
            _ if is_limited(element) => Self::Limited,
            "pre" => Self::Code,
            "blockquote" => Self::Quote,
            "table" => Self::Table,
            "ul" | "menu" | "dl" => Self::List { ordered: false },
            "ol" => Self::List { ordered: true },
            "li" | "dt" => Self::Item { deeper: 0 },
            "dd" => Self::Item { deeper: 1 },
            name if is_block_level(name) => Self::Boundary,
            _ => Self::Inline,
        }
    }
}

/// Controls, scripts, inert or hidden content, and navigation.
pub(crate) fn is_limited(element: Element<'_>) -> bool {
    element.attr("hidden").is_some()
        || matches!(
            element.name(),
            "head"
                | "script"
                | "style"
                | "noscript"
                | "template"
                | "iframe"
                | "svg"
                | "button"
                | "select"
                | "textarea"
                | "nav"
        )
}

/// Elements that surround the article, unless they stand inside it.
fn is_page_chrome(name: &str) -> bool {
    matches!(name, "aside" | "footer" | "header")
}

fn is_article(name: &str) -> bool {
    matches!(name, "article" | "main")
}

/// Elements of which the text does not continue the text before them.
pub(crate) fn is_block_level(name: &str) -> bool {
    matches!(
        name,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "body"
            | "caption"
            | "center"
            | "dd"
            | "details"
            | "dialog"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hr"
            | "html"
            | "legend"
            | "li"
            | "main"
            | "menu"
            | "ol"
            | "option"
            | "p"
            | "pre"
            | "section"
            | "summary"
            | "table"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "tr"
            | "ul"
    )
}

/// The item of one open list that receives text.
#[derive(Debug, Clone, Copy)]
enum ItemState {
    /// Text starts a new item.
    Empty,
    /// Text continues the item at this index.
    Open(usize),
    /// Another block cut the item, so its remaining text is a paragraph.
    Cut,
}

#[derive(Debug)]
struct OpenList {
    depth: u8,
    item_depth: u8,
    item: ItemState,
}

/// A heading element that is open and has no text yet.
#[derive(Debug, Clone, Copy)]
struct OpenHeading {
    level: u8,
    /// `Converter::limited` where the heading started. Deeper text is not its text.
    limited: usize,
}

#[derive(Debug, Default)]
struct Converter {
    output: Vec<Converted>,
    /// Text since the last boundary, with its source whitespace.
    text: String,
    /// `<br>` elements since the last visible character.
    line_breaks: u8,
    limited: usize,
    articles: usize,
    open_heading: Option<OpenHeading>,
    /// Open paragraph elements that hold a table.
    paragraphs: usize,
    /// Open quotes, one inside the other, and the lines of the outermost one.
    quotes: usize,
    quote_lines: Vec<String>,
    /// Open lists, and the items of the block that the outermost one builds.
    lists: Vec<OpenList>,
    ordered: bool,
    items: Vec<DocumentListItem>,
}

impl Converter {
    fn new(root: Element<'_>) -> Self {
        let mut converter = Self::default();
        let mut chrome = false;
        for ancestor in root.ancestors() {
            converter.limited += usize::from(is_limited(ancestor));
            converter.articles += usize::from(is_article(ancestor.name()));
            chrome |= is_page_chrome(ancestor.name());
        }
        if chrome && converter.articles == 0 {
            converter.limited += 1;
        }
        converter
    }

    /// Opens an element. `None` means that its children are already used.
    fn enter(&mut self, element: Element<'_>) -> Option<Leave> {
        let name = element.name();
        if is_page_chrome(name) && self.articles == 0 {
            self.flush();
            self.limited += 1;
            return Some(Leave::Limited);
        }
        match Role::of(element) {
            Role::Heading(level) => {
                if !element.elements().skip(1).any(is_content) {
                    if let Some(text) = normalized_text(element) {
                        self.heading(level, text);
                    }
                    return None;
                }
                // The parser leaves what follows an unclosed heading inside it, so the heading is
                // only the first text.
                self.flush();
                self.open_heading = Some(OpenHeading {
                    level,
                    limited: self.limited,
                });
                Some(Leave::Heading)
            }
            Role::Paragraph if self.limited == 0 && holds_table(element) => {
                self.flush();
                self.paragraphs += 1;
                Some(Leave::Paragraph)
            }
            Role::Paragraph => {
                self.paragraph(element);
                None
            }
            Role::Limited => {
                self.flush_if_block_level(name);
                self.limited += 1;
                Some(Leave::Limited)
            }
            _ if self.limited > 0 => Some(Leave::Inline),
            Role::Code => {
                self.code(element);
                None
            }
            Role::Table => {
                if let Some(table) = table::read(element) {
                    self.table(table);
                    None
                } else {
                    self.flush();
                    Some(Leave::Boundary)
                }
            }
            Role::Quote => {
                self.flush();
                if self.quotes == 0 {
                    self.cut_list();
                }
                self.quotes += 1;
                Some(Leave::Quote)
            }
            Role::List { ordered } => {
                self.open_list(ordered);
                Some(Leave::List)
            }
            Role::Item { deeper } => Some(self.open_item(deeper)),
            Role::LineBreak => {
                self.line_break();
                None
            }
            Role::Boundary => {
                self.flush();
                if is_article(name) {
                    self.articles += 1;
                    return Some(Leave::Article);
                }
                Some(Leave::Boundary)
            }
            Role::Inline => Some(Leave::Inline),
        }
    }

    fn leave(&mut self, leave: Leave) {
        match leave {
            Leave::Inline => {}
            Leave::Boundary => self.flush(),
            Leave::Limited => self.limited = self.limited.saturating_sub(1),
            Leave::Heading => {
                self.flush();
                self.open_heading = None;
            }
            Leave::Paragraph => {
                self.flush();
                self.paragraphs = self.paragraphs.saturating_sub(1);
            }
            Leave::Article => {
                self.flush();
                self.articles = self.articles.saturating_sub(1);
            }
            Leave::Item => {
                self.flush();
                if let Some(list) = self.lists.last_mut() {
                    list.item = ItemState::Empty;
                    list.item_depth = list.depth;
                }
            }
            Leave::List => {
                self.flush();
                self.lists.pop();
                if self.lists.is_empty() {
                    self.emit_list();
                }
            }
            Leave::Quote => {
                self.flush();
                self.quotes = self.quotes.saturating_sub(1);
                if self.quotes == 0 {
                    self.emit_quote();
                }
            }
        }
    }

    fn finish(mut self) -> Vec<Converted> {
        self.flush();
        self.output
    }

    fn push_text(&mut self, text: &str) {
        if self.limited > self.open_heading.map_or(0, |heading| heading.limited) {
            return;
        }
        if !text.trim().is_empty() {
            self.line_breaks = 0;
        }
        self.text.push_str(text);
    }

    /// One line break is a space, as in a paragraph element; two in a row end the paragraph.
    fn line_break(&mut self) {
        self.text.push(' ');
        self.line_breaks = self.line_breaks.saturating_add(1);
        if self.line_breaks >= 2 {
            self.flush();
        }
    }

    fn flush_if_block_level(&mut self, name: &str) {
        if self.limited == 0 && (is_block_level(name) || name == "nav") {
            self.flush();
        }
    }

    /// Ends the current run of text and gives it to the innermost open quote or list item.
    fn flush(&mut self) {
        self.line_breaks = 0;
        let text = collapse(&std::mem::take(&mut self.text));
        if text.is_empty() {
            return;
        }
        if let Some(heading) = self.open_heading.take() {
            self.heading(heading.level, text);
        } else {
            self.place(text, self.paragraphs == 0);
        }
    }

    fn place(&mut self, text: String, loose: bool) {
        if self.quotes > 0 {
            self.quote_lines.push(text);
            return;
        }
        let Some(list) = self.lists.last_mut() else {
            self.emit(paragraph_block(text), loose);
            return;
        };
        match list.item {
            ItemState::Cut => self.emit(paragraph_block(text), false),
            ItemState::Open(index) => {
                if let Some(item) = self.items.get_mut(index) {
                    item.text.push(' ');
                    item.text.push_str(&text);
                }
            }
            ItemState::Empty => {
                list.item = ItemState::Open(self.items.len());
                self.items.push(DocumentListItem {
                    depth: list.item_depth,
                    text,
                });
            }
        }
    }

    fn heading(&mut self, level: u8, text: String) {
        if self.limited == 0 {
            self.flush();
            if self.quotes > 0 {
                self.quote_lines.push(text);
                return;
            }
        }
        self.cut_list();
        self.emit(heading_block(level, text), false);
    }

    fn paragraph(&mut self, element: Element<'_>) {
        self.flush();
        let Some(text) = normalized_text(element) else {
            return;
        };
        if let Some(heading) = self.open_heading.take() {
            self.heading(heading.level, text);
        } else if self.limited > 0 {
            self.emit(paragraph_block(text), false);
        } else {
            self.place(text, false);
        }
    }

    fn code(&mut self, element: Element<'_>) {
        self.flush();
        let text = preformatted_text(element);
        if text.trim().is_empty() {
            return;
        }
        self.cut();
        self.emit(
            DocumentBlock::Code {
                block_id: unassigned(),
                language: declared_language(element),
                text,
            },
            false,
        );
    }

    fn table(&mut self, table: DataTable) {
        self.flush();
        if table.caption.is_none() && table.header.is_empty() && table.rows.is_empty() {
            return;
        }
        self.cut();
        if let Some(caption) = table.caption {
            self.emit(paragraph_block(caption), false);
        }
        if !(table.header.is_empty() && table.rows.is_empty()) {
            self.emit(
                DocumentBlock::Table {
                    block_id: unassigned(),
                    header: table.header,
                    rows: table.rows,
                },
                false,
            );
        }
    }

    fn open_list(&mut self, ordered: bool) {
        self.flush();
        let depth = self
            .lists
            .last()
            .map_or(0, |list| list.item_depth.saturating_add(1));
        if self.lists.is_empty() {
            self.ordered = ordered;
        }
        self.lists.push(OpenList {
            depth,
            item_depth: depth,
            item: ItemState::Empty,
        });
    }

    fn open_item(&mut self, deeper: u8) -> Leave {
        self.flush();
        let Some(list) = self.lists.last_mut() else {
            return Leave::Boundary;
        };
        list.item = ItemState::Empty;
        list.item_depth = list.depth.saturating_add(deeper);
        Leave::Item
    }

    /// Ends the open quote and the open list block, so that another block can stand here.
    fn cut(&mut self) {
        self.open_heading = None;
        self.emit_quote();
        self.cut_list();
    }

    fn cut_list(&mut self) {
        self.emit_list();
        for list in &mut self.lists {
            list.item = ItemState::Cut;
        }
    }

    fn emit_list(&mut self) {
        let items = std::mem::take(&mut self.items);
        if !items.is_empty() {
            let ordered = self.ordered;
            self.emit(
                DocumentBlock::List {
                    block_id: unassigned(),
                    ordered,
                    items,
                },
                false,
            );
        }
    }

    fn emit_quote(&mut self) {
        let lines = std::mem::take(&mut self.quote_lines);
        if !lines.is_empty() {
            self.emit(
                DocumentBlock::Quote {
                    block_id: unassigned(),
                    text: lines.join("\n"),
                },
                false,
            );
        }
    }

    fn emit(&mut self, block: DocumentBlock, loose: bool) {
        self.output.push(Converted { block, loose });
    }
}

/// Elements that end a heading. A `div` does not, because pages break a long heading with it.
fn is_content(element: Element<'_>) -> bool {
    matches!(
        Role::of(element),
        Role::Heading(_)
            | Role::Paragraph
            | Role::Code
            | Role::Quote
            | Role::Table
            | Role::List { .. }
    )
}

/// Without a doctype, the parser does not close a paragraph before a table.
fn holds_table(paragraph: Element<'_>) -> bool {
    paragraph
        .elements()
        .any(|element| element.name() == "table")
}

/// `assemble_document` replaces this identifier.
const fn unassigned() -> BlockId {
    BlockId(uuid::Uuid::nil())
}

pub(crate) fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Text of an element in which a block element or a line break separates words.
pub(crate) fn inline_text(element: Element<'_>) -> String {
    let mut text = String::new();
    visit_text(element, |part| match part {
        TextPart::Text(part) => text.push_str(part),
        TextPart::Break | TextPart::Edge => text.push(' '),
    });
    text
}

/// Text of a `pre` element as a browser shows it: source whitespace, and a new line where a line
/// break or a block element starts one.
fn preformatted_text(element: Element<'_>) -> String {
    let mut text = String::new();
    let mut new_line = false;
    visit_text(element, |part| match part {
        TextPart::Text(part) => {
            if new_line && !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            new_line = false;
            text.push_str(part);
        }
        TextPart::Break => text.push('\n'),
        TextPart::Edge => new_line = true,
    });
    text
}

enum TextPart<'a> {
    Text(&'a str),
    Break,
    /// The start or the end of a block element.
    Edge,
}

fn visit_text<'a>(root: Element<'a>, mut visit: impl FnMut(TextPart<'a>)) {
    let mut steps = root.children().map(Some).collect::<Vec<_>>();
    steps.reverse();
    while let Some(step) = steps.pop() {
        match step {
            None => visit(TextPart::Edge),
            Some(Child::Text(text)) => visit(TextPart::Text(text)),
            Some(Child::Element(element)) if element.name() == "br" => visit(TextPart::Break),
            Some(Child::Element(element)) if is_limited(element) => {}
            Some(Child::Element(element)) => {
                if is_block_level(element.name()) {
                    visit(TextPart::Edge);
                    steps.push(None);
                }
                let first = steps.len();
                steps.extend(element.children().map(Some));
                if let Some(children) = steps.get_mut(first..) {
                    children.reverse();
                }
            }
        }
    }
}

/// The language that the source declares, on the `pre` element or on a `code` element inside it: the
/// class `language-*` that the HTML Standard suggests, its short form `lang-*`, or a data attribute.
fn declared_language(pre: Element<'_>) -> Option<String> {
    pre.elements()
        .filter(|element| matches!(element.name(), "pre" | "code"))
        .find_map(|element| {
            element
                .attr("class")
                .into_iter()
                .flat_map(str::split_whitespace)
                .find_map(|class| {
                    class
                        .strip_prefix("language-")
                        .or_else(|| class.strip_prefix("lang-"))
                })
                .or_else(|| element.attr("data-lang"))
                .or_else(|| element.attr("data-language"))
                .map(str::trim)
                .filter(|language| !language.is_empty())
                .map(str::to_owned)
        })
}
