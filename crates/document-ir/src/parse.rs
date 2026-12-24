//! Drives the HTML parser within limits on the tree and on the work.
//!
//! The parser compares each attribute of a tag with all earlier ones, and it searches the open
//! elements for almost every tag. A small page can make both take minutes, and nothing can cancel a
//! parse, so the steps are counted. A count gives the same answer on every run; a clock does not.

use std::cell::Cell;

use ego_tree::NodeId;
use html5ever::TokenizerResult;
use html5ever::tokenizer::{
    BufferQueue, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
};
use html5ever::tree_builder::{TreeBuilder, TreeBuilderOpts};

use crate::dom::{DomSink, HtmlDom};

/// Source bytes that the parser gets at once.
const CHUNK_BYTES: usize = 64 * 1_024;
/// Attributes allowed for each allowed node. An attribute takes as much memory as a short text.
const ATTRIBUTES_PER_NODE: usize = 8;
/// Steps of the parser allowed for each allowed node.
const STEPS_PER_NODE: usize = 400;

/// Parses `source`, or returns `None` as soon as the page is over a limit that follows from
/// `max_nodes`, so that its whole tree is never in memory.
pub(crate) fn parse(source: &str, max_nodes: usize) -> Option<HtmlDom> {
    let mut parser = Parser {
        tokenizer: Tokenizer::new(
            CountTokens {
                builder: TreeBuilder::new(DomSink::new(), TreeBuilderOpts::default()),
                tokens: Cell::new(0),
                tags: Cell::new(0),
            },
            TokenizerOpts::default(),
        ),
        input: BufferQueue::default(),
        max_nodes,
        attribute_steps: 0,
        open: Open::Nothing,
    };
    let mut rest = source;
    while !rest.is_empty() {
        // Each piece has one `<` at most, and at its start. The search stays inside the chunk, or a
        // long script would be searched again for every chunk of it.
        let (chunk, _) = rest.split_at(rest.floor_char_boundary(CHUNK_BYTES));
        let end = chunk
            .bytes()
            .skip(1)
            .position(|byte| byte == b'<')
            .map_or(chunk.len(), |at| at + 1);
        let (piece, tail) = rest.split_at(end);
        parser.push(piece)?;
        rest = tail;
    }
    parser.finish()
}

/// What the tokenizer has read and not given to the tree builder yet.
enum Open {
    Nothing,
    /// A comment, a doctype or something else without attributes.
    Other,
    Tag(TagScan),
}

struct Parser {
    tokenizer: Tokenizer<CountTokens>,
    input: BufferQueue,
    max_nodes: usize,
    /// Comparisons of attributes in the tags that are complete.
    attribute_steps: usize,
    open: Open,
}

impl Parser {
    fn push(&mut self, piece: &str) -> Option<()> {
        let mut rest = piece;
        if let Some(after) = piece.strip_prefix('<') {
            // The tokenizer decides here whether an earlier `<` was text.
            if self.feed("<") {
                self.open = Open::Nothing;
            }
            if matches!(self.open, Open::Nothing) {
                self.open = TagScan::start(after).map_or(Open::Other, Open::Tag);
            }
            rest = after;
        }
        let steps = self.steps();
        if let Open::Tag(scan) = &mut self.open {
            let allowed = self
                .max_nodes
                .saturating_mul(STEPS_PER_NODE)
                .saturating_sub(steps);
            if let Some(end) = scan.read(rest, allowed) {
                let (start, tail) = rest.split_at(end);
                if !self.feed(start) {
                    return None;
                }
                // It was text, for example in a script.
                self.open = Open::Nothing;
                rest = tail;
            }
        }
        let tags = self.tokenizer.sink.tags.get();
        if self.feed(rest) {
            if let Open::Tag(scan) = &self.open
                && self.tokenizer.sink.tags.get() > tags
            {
                self.attribute_steps = self.attribute_steps.saturating_add(scan.steps());
            }
            self.open = Open::Nothing;
        }
        self.within_limits().then_some(())
    }

    /// Gives `text` to the tokenizer. Returns whether that ended a token.
    fn feed(&self, text: &str) -> bool {
        let before = self.tokenizer.sink.tokens.get();
        if !text.is_empty() {
            self.input.push_back(text.into());
        }
        // It stops after a script element, for a caller that runs scripts.
        while !matches!(self.tokenizer.feed(&self.input), TokenizerResult::Done) {}
        self.tokenizer.sink.tokens.get() > before
    }

    fn steps(&self) -> usize {
        self.attribute_steps
            .saturating_add(self.tokenizer.sink.builder.sink.steps())
    }

    fn within_limits(&self) -> bool {
        let (nodes, attributes) = self.tokenizer.sink.builder.sink.size();
        nodes <= self.max_nodes
            && attributes <= self.max_nodes.saturating_mul(ATTRIBUTES_PER_NODE)
            && self.steps() <= self.max_nodes.saturating_mul(STEPS_PER_NODE)
    }

    fn finish(self) -> Option<HtmlDom> {
        // The parser adds the elements that the source leaves out only when the input ends.
        self.tokenizer.end();
        self.within_limits()
            .then(|| self.tokenizer.sink.builder.sink.into_dom())
    }
}

/// Counts what the tokenizer gives to the tree builder.
struct CountTokens {
    builder: TreeBuilder<NodeId, DomSink>,
    tokens: Cell<usize>,
    tags: Cell<usize>,
}

impl TokenSink for CountTokens {
    type Handle = NodeId;

    fn process_token(&self, token: Token, line: u64) -> TokenSinkResult<NodeId> {
        // An error can come from inside a tag.
        if !matches!(token, Token::ParseError(_)) {
            self.tokens.set(self.tokens.get() + 1);
        }
        if matches!(token, Token::TagToken(_)) {
            self.tags.set(self.tags.get() + 1);
        }
        self.builder.process_token(token, line)
    }

    fn end(&self) {
        self.builder.end();
    }

    fn adjusted_current_node_present_but_not_in_html_namespace(&self) -> bool {
        self.builder
            .adjusted_current_node_present_but_not_in_html_namespace()
    }
}

/// Counts the attributes of one tag as the tokenizer will, before it gets them.
struct TagScan {
    at: At,
    attributes: usize,
}

#[derive(Clone, Copy)]
enum At {
    /// Right after the `<`. The slash of an end tag does not end its name.
    Start,
    TagName,
    /// Where an attribute can start.
    Gap,
    Name,
    AfterName,
    BeforeValue,
    Value,
    Quoted(u8),
    End,
}

impl TagScan {
    /// `text` follows a `<`. `None` means that it starts no tag.
    fn start(text: &str) -> Option<Self> {
        text.strip_prefix('/')
            .unwrap_or(text)
            .starts_with(|first: char| first.is_ascii_alphabetic())
            .then_some(Self {
                at: At::Start,
                attributes: 0,
            })
    }

    /// Comparisons of each attribute with all earlier ones.
    const fn steps(&self) -> usize {
        self.attributes.saturating_mul(self.attributes) / 2
    }

    /// Reads more of the tag. Returns the end of the part after which the tag takes more than
    /// `allowed` steps.
    fn read(&mut self, text: &str, allowed: usize) -> Option<usize> {
        for (index, byte) in text.bytes().enumerate() {
            let before = self.attributes;
            self.at = self.next(byte);
            if self.attributes > before && self.steps() > allowed {
                // A name starts here. It can be a character of several bytes.
                return Some(text.floor_char_boundary(index));
            }
        }
        None
    }

    fn next(&mut self, byte: u8) -> At {
        let space = matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c');
        match (self.at, byte) {
            (At::Start, _) => At::TagName,
            (At::Quoted(quote), _) if byte == quote => At::Gap,
            (At::Quoted(quote), _) => At::Quoted(quote),
            (At::End, _) | (_, b'>') => At::End,
            (At::BeforeValue, _) if space => At::BeforeValue,
            (At::BeforeValue, b'"' | b'\'') => At::Quoted(byte),
            (At::BeforeValue, _) => At::Value,
            (At::Value, _) if !space => At::Value,
            (At::Name | At::AfterName, b'=') => At::BeforeValue,
            (At::Name | At::AfterName, _) if space => At::AfterName,
            (_, b'/') => At::Gap,
            (At::TagName, _) if !space => At::TagName,
            (At::Name, _) => At::Name,
            (At::TagName | At::Gap | At::Value, _) if space => At::Gap,
            (At::TagName | At::Gap | At::Value | At::AfterName, _) => {
                self.attributes += 1;
                At::Name
            }
        }
    }
}
