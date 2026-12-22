//! HTML → the reader's document model: a flat list of blocks, each a run of
//! styled spans. Nesting (quotes, lists) becomes an indent level; CSS is ignored.
//!
//! Saved places and highlights count these blocks, so how a page is split
//! must not change.

use std::collections::HashMap;

use crate::dom::{self, Dom};

pub const BOLD: u8 = 1;
pub const ITALIC: u8 = 2;
pub const CODE: u8 = 4;
pub const SUP: u8 = 8;
pub const SUB: u8 = 16;
pub const STRIKE: u8 = 32;
pub const UNDERLINE: u8 = 64;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Text,
    /// Level 1 to 6.
    Heading(u8),
    Code,
    Image,
    Rule,
}

#[derive(Clone, Default, Debug, PartialEq)]
pub struct Span {
    pub text: String,
    pub style: u8,
    /// Link target: a URL, or `#chapter:anchor` inside a book.
    pub link: Option<String>,
}

#[derive(Clone, Default, Debug)]
pub struct Block {
    pub kind: Kind,
    pub spans: Vec<Span>,
    pub indent: u8,
    pub quote: bool,
    /// The picture of an image block.
    pub src: String,
}

impl Block {
    pub fn text(&self) -> String {
        self.spans.iter().map(|s| s.text.as_str()).collect()
    }
}

#[derive(Default, Debug)]
pub struct Chapter {
    pub blocks: Vec<Block>,
    /// Element id → index of the block it starts.
    pub anchors: HashMap<String, usize>,
}

impl Chapter {
    pub fn text(&self) -> String {
        let mut out = String::new();
        for b in &self.blocks {
            b.spans.iter().for_each(|s| out.push_str(&s.text));
            out.push('\n');
        }
        out
    }
}

/// How a document's own addresses become ones the reader can load.
pub struct Resolve<'a> {
    /// Image `src` → resource path or URL.
    pub image: &'a dyn Fn(&str) -> String,
    /// Link `href` → target, or None to drop the link.
    pub link: &'a dyn Fn(&str) -> Option<String>,
}

pub fn parse(html: &str, resolve: &Resolve) -> Chapter {
    walk(&dom::parse(html), resolve)
}

/// The words of a fragment, one block to a line.
pub fn plain(html: &str) -> String {
    if !html.contains(['<', '&']) {
        let mut out = String::with_capacity(html.len());
        squeeze(html, &mut true, &mut out);
        out.truncate(out.trim_end().len());
        if !out.is_empty() {
            out.push('\n');
        }
        return out;
    }
    let resolve = Resolve {
        image: &|_| String::new(),
        link: &|_| None,
    };
    parse(html, &resolve).text()
}

pub fn walk(dom: &Dom, resolve: &Resolve) -> Chapter {
    let mut w = Walk {
        dom,
        resolve,
        chapter: Chapter::default(),
        spans: vec![],
        kind: Kind::Text,
        indent: 0,
        quote: 0,
        pre: false,
        style: 0,
        link: None,
        lists: vec![],
        space: true,
        depth: 0,
    };
    w.node(0);
    w.flush();
    w.chapter
}

/// Adds `text` with runs of white space as single spaces. `space` says
/// whether what came before ends in one.
fn squeeze(text: &str, space: &mut bool, out: &mut String) {
    let mut from = 0;
    for (at, c) in text.char_indices() {
        if c.is_whitespace() && c != '\u{a0}' {
            out.push_str(&text[from..at]);
            from = at + c.len_utf8();
            if !*space {
                out.push(' ');
            }
            *space = true;
        } else {
            *space = false;
        }
    }
    out.push_str(&text[from..]);
}

struct Walk<'a> {
    dom: &'a Dom<'a>,
    resolve: &'a Resolve<'a>,
    chapter: Chapter,
    spans: Vec<Span>,
    kind: Kind,
    indent: u8,
    quote: u8,
    pre: bool,
    style: u8,
    link: Option<String>,
    /// Open lists: the next number of an ordered one, None for bullets.
    lists: Vec<Option<u32>>,
    /// The text so far ends in white space (or nothing), so more is dropped.
    space: bool,
    depth: usize,
}

impl Walk<'_> {
    fn flush(&mut self) {
        let mut spans = std::mem::take(&mut self.spans);
        if let Some(last) = spans.last_mut() {
            last.text.truncate(last.text.trim_end().len());
        }
        spans.retain(|s| !s.text.is_empty());
        if spans.iter().any(|s| !s.text.trim().is_empty()) {
            self.chapter.blocks.push(Block {
                kind: self.kind,
                spans,
                indent: self.indent,
                quote: self.quote > 0,
                src: String::new(),
            });
        }
        self.kind = if self.pre { Kind::Code } else { Kind::Text };
        self.space = true;
    }

    /// The span that text of the current style goes to.
    fn span(&mut self) -> &mut String {
        let same = |s: &Span| s.style == self.style && s.link == self.link;
        if !self.spans.last().is_some_and(same) {
            self.spans.push(Span {
                text: String::new(),
                style: self.style,
                link: self.link.clone(),
            });
        }
        let last = self.spans.len() - 1;
        &mut self.spans[last].text
    }

    fn text(&mut self, text: &str) {
        if self.pre {
            if text.contains('\r') {
                let text = text.replace("\r\n", "\n").replace('\r', "\n");
                self.span().push_str(&text);
            } else if !text.is_empty() {
                self.span().push_str(text);
            }
            return;
        }
        let mut space = self.space;
        if space && text.chars().all(|c| c.is_whitespace() && c != '\u{a0}') {
            return;
        }
        squeeze(text, &mut space, self.span());
        self.space = space;
    }

    fn block(&mut self, node: u32) {
        self.flush();
        self.children(node);
        self.flush();
    }

    fn inline(&mut self, node: u32, style: u8) {
        let old = self.style;
        self.style |= style;
        self.children(node);
        self.style = old;
    }

    fn children(&mut self, node: u32) {
        let dom = self.dom;
        dom.children(node).for_each(|child| self.node(child));
    }

    fn image(&mut self, src: &str) {
        if src.is_empty() || src.starts_with("data:") {
            return;
        }
        self.flush();
        self.chapter.blocks.push(Block {
            kind: Kind::Image,
            src: (self.resolve.image)(src),
            indent: self.indent,
            ..Default::default()
        });
    }

    fn node(&mut self, node: u32) {
        if self.depth >= 128 {
            let text = self.dom.text(node);
            return self.text(&text);
        }
        self.depth += 1;
        self.element(node);
        self.depth -= 1;
    }

    fn element(&mut self, node: u32) {
        let dom = self.dom;
        let name = dom.name(node);
        if name.is_empty() {
            return self.text(&dom.node(node).text);
        }
        if let Some(id) = dom
            .attr(node, "id")
            .or_else(|| dom.attr(node, "name").filter(|_| name == "a"))
        {
            let here = self.chapter.blocks.len();
            self.chapter.anchors.entry(id.into()).or_insert(here);
        }
        match name {
            "script" | "style" | "head" | "template" | "noscript" | "iframe" | "form"
            | "button" | "input" | "select" | "textarea" | "object" | "video" | "audio" => {}
            "br" => {
                self.span().push('\n');
                self.space = true;
            }
            "hr" => {
                self.flush();
                self.chapter.blocks.push(Block {
                    kind: Kind::Rule,
                    ..Default::default()
                });
            }
            "img" => {
                let src = ["src", "data-src", "recindex"]
                    .iter()
                    .find_map(|a| dom.attr(node, a));
                self.image(src.unwrap_or_default());
            }
            "svg" => {
                // An EPUB cover page is usually an <svg> wrapping one <image>.
                for n in dom.descendants(node).filter(|n| dom.name(*n) == "image") {
                    let src = dom.attr(n, "xlink:href").or(dom.attr(n, "href"));
                    self.image(src.unwrap_or_default());
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.flush();
                self.kind = Kind::Heading(name.as_bytes()[1] - b'0');
                self.children(node);
                self.flush();
            }
            "blockquote" | "dd" => {
                let quote = (name == "blockquote") as u8;
                self.flush();
                self.indent += 1;
                self.quote += quote;
                self.children(node);
                self.flush();
                self.indent -= 1;
                self.quote -= quote;
            }
            "ul" | "ol" => {
                self.flush();
                let start = dom.attr(node, "start").and_then(|s| s.parse().ok());
                self.lists.push((name == "ol").then(|| start.unwrap_or(1)));
                self.indent += 1;
                self.children(node);
                self.flush();
                self.indent -= 1;
                self.lists.pop();
            }
            "li" => {
                self.flush();
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        *n = n.wrapping_add(1);
                        format!("{}. ", n.wrapping_sub(1))
                    }
                    _ => "• ".into(),
                };
                self.spans.push(Span {
                    text: marker,
                    ..Default::default()
                });
                self.children(node);
                self.flush();
            }
            "pre" => {
                self.flush();
                self.pre = true;
                self.kind = Kind::Code;
                self.inline(node, CODE);
                self.pre = false;
                self.flush();
            }
            "td" | "th" => {
                if !self.spans.is_empty() {
                    self.span().push_str(" │ ");
                    self.space = true;
                }
                self.inline(node, if name == "th" { BOLD } else { 0 });
            }
            "b" | "strong" => self.inline(node, BOLD),
            "i" | "em" | "cite" | "dfn" | "var" => self.inline(node, ITALIC),
            "code" | "kbd" | "samp" | "tt" => self.inline(node, CODE),
            "sup" => self.inline(node, SUP),
            "sub" => self.inline(node, SUB),
            "s" | "strike" | "del" => self.inline(node, STRIKE),
            "u" | "ins" => self.inline(node, UNDERLINE),
            "a" => {
                let old = self.link.take();
                self.link = dom.attr(node, "href").and_then(self.resolve.link);
                self.children(node);
                self.link = old;
            }
            "p" | "div" | "section" | "article" | "main" | "header" | "footer" | "aside"
            | "figure" | "figcaption" | "address" | "center" | "dl" | "dt" | "details"
            | "summary" | "body" | "table" | "tr" | "caption" | "nav" => self.block(node),
            _ => self.children(node),
        }
    }
}
