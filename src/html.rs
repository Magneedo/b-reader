//! HTML → the reader's document model: a flat list of blocks, each a run of
//! styled spans. Nesting (quotes, lists) becomes an indent level; CSS is ignored.

use std::collections::HashMap;

use dom_query::{Document, NodeRef};
use serde::Serialize;

pub const BOLD: u8 = 1;
pub const ITALIC: u8 = 2;
pub const CODE: u8 = 4;
pub const SUP: u8 = 8;
pub const SUB: u8 = 16;
pub const STRIKE: u8 = 32;
pub const UNDERLINE: u8 = 64;

fn zero(v: &u8) -> bool {
    *v == 0
}

#[derive(Serialize, Clone, Default, Debug, PartialEq)]
pub struct Span {
    pub t: String,
    #[serde(skip_serializing_if = "zero")]
    pub f: u8,
    /// Link target: a URL, or `#chapter:anchor` inside a book.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub a: Option<String>,
}

#[derive(Serialize, Clone, Default, Debug)]
pub struct Block {
    /// p, h1–h6, pre, img or hr.
    pub k: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub s: Vec<Span>,
    #[serde(rename = "in", skip_serializing_if = "zero")]
    pub indent: u8,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub q: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub src: Option<String>,
}

impl Block {
    pub fn text(&self) -> String {
        self.s.iter().map(|s| s.t.as_str()).collect()
    }
}

#[derive(Serialize, Default, Debug)]
pub struct Chapter {
    pub blocks: Vec<Block>,
    /// Element id → index of the block it starts.
    pub anchors: HashMap<String, usize>,
}

impl Chapter {
    pub fn text(&self) -> String {
        let mut out = String::new();
        for b in &self.blocks {
            out.push_str(&b.text());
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
    let doc = Document::from(html);
    let mut w = Walk {
        resolve,
        chapter: Chapter::default(),
        spans: vec![],
        kind: "p",
        indent: 0,
        quote: 0,
        pre: false,
        flags: 0,
        href: None,
        lists: vec![],
        space: true,
        depth: 0,
    };
    w.node(&doc.root());
    w.flush();
    w.chapter
}

struct Walk<'a> {
    resolve: &'a Resolve<'a>,
    chapter: Chapter,
    spans: Vec<Span>,
    kind: &'static str,
    indent: u8,
    quote: u8,
    pre: bool,
    flags: u8,
    href: Option<String>,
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
            last.t.truncate(last.t.trim_end().len());
        }
        if spans.iter().any(|s| !s.t.trim().is_empty()) {
            self.chapter.blocks.push(Block {
                k: self.kind,
                s: spans,
                indent: self.indent,
                q: self.quote > 0,
                src: None,
            });
        }
        self.kind = if self.pre { "pre" } else { "p" };
        self.space = true;
    }

    fn push(&mut self, t: &str) {
        match self.spans.last_mut() {
            Some(s) if s.f == self.flags && s.a == self.href => s.t.push_str(t),
            _ => self.spans.push(Span {
                t: t.into(),
                f: self.flags,
                a: self.href.clone(),
            }),
        }
    }

    fn text(&mut self, t: &str) {
        if self.pre {
            return self.push(t);
        }
        let mut out = String::with_capacity(t.len());
        for c in t.chars() {
            if c.is_whitespace() && c != '\u{a0}' {
                if !self.space {
                    out.push(' ');
                }
                self.space = true;
            } else {
                out.push(c);
                self.space = false;
            }
        }
        if !out.is_empty() {
            self.push(&out);
        }
    }

    fn block(&mut self, node: &NodeRef) {
        self.flush();
        self.children(node);
        self.flush();
    }

    fn inline(&mut self, node: &NodeRef, flag: u8) {
        let old = self.flags;
        self.flags |= flag;
        self.children(node);
        self.flags = old;
    }

    fn children(&mut self, node: &NodeRef) {
        for child in node.children_it(false) {
            self.node(&child);
        }
    }

    fn image(&mut self, src: &str) {
        if src.is_empty() || src.starts_with("data:") {
            return;
        }
        self.flush();
        let src = (self.resolve.image)(src);
        self.chapter.blocks.push(Block {
            k: "img",
            src: Some(src),
            indent: self.indent,
            ..Default::default()
        });
    }

    fn node(&mut self, node: &NodeRef) {
        if self.depth >= 128 {
            self.text(&node.text());
            return;
        }
        self.depth += 1;
        self.node_inner(node);
        self.depth -= 1;
    }

    fn node_inner(&mut self, node: &NodeRef) {
        if node.is_text() {
            return self.text(&node.text());
        }
        let Some(name) = node.node_name() else {
            return self.children(node);
        };
        if let Some(id) = node
            .attr("id")
            .or_else(|| node.attr("name").filter(|_| &*name == "a"))
        {
            self.chapter
                .anchors
                .entry(id.to_string())
                .or_insert(self.chapter.blocks.len());
        }
        match &*name {
            "script" | "style" | "head" | "template" | "noscript" | "iframe" | "form"
            | "button" | "input" | "select" | "textarea" | "object" | "video" | "audio" => {}
            "br" => {
                self.push("\n");
                self.space = true;
            }
            "hr" => {
                self.flush();
                self.chapter.blocks.push(Block {
                    k: "hr",
                    ..Default::default()
                });
            }
            "img" => {
                let src = ["src", "data-src", "recindex"]
                    .iter()
                    .find_map(|a| node.attr(a));
                self.image(&src.unwrap_or_default());
            }
            "svg" => {
                // An EPUB cover page is usually an <svg> wrapping one <image>.
                for n in node.descendants_it().filter(|n| n.has_name("image")) {
                    self.image(
                        &n.attr("xlink:href")
                            .or_else(|| n.attr("href"))
                            .unwrap_or_default(),
                    );
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.flush();
                self.kind = match &*name {
                    "h1" => "h1",
                    "h2" => "h2",
                    "h3" => "h3",
                    "h4" => "h4",
                    "h5" => "h5",
                    _ => "h6",
                };
                self.children(node);
                self.flush();
            }
            "blockquote" | "dd" => {
                self.flush();
                self.indent += 1;
                self.quote += (&*name == "blockquote") as u8;
                self.children(node);
                self.flush();
                self.indent -= 1;
                self.quote -= (&*name == "blockquote") as u8;
            }
            "ul" | "ol" => {
                self.flush();
                let start = node.attr("start").and_then(|s| s.parse().ok()).unwrap_or(1);
                self.lists.push((&*name == "ol").then_some(start));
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
                        *n += 1;
                        format!("{}. ", *n - 1)
                    }
                    _ => "• ".into(),
                };
                self.spans.push(Span {
                    t: marker,
                    f: 0,
                    a: None,
                });
                self.children(node);
                self.flush();
            }
            "pre" => {
                self.flush();
                self.pre = true;
                self.kind = "pre";
                self.inline(node, CODE);
                self.pre = false;
                self.flush();
            }
            "td" | "th" => {
                if !self.spans.is_empty() {
                    self.push(" │ ");
                    self.space = true;
                }
                self.inline(node, if &*name == "th" { BOLD } else { 0 });
            }
            "b" | "strong" => self.inline(node, BOLD),
            "i" | "em" | "cite" | "dfn" | "var" => self.inline(node, ITALIC),
            "code" | "kbd" | "samp" | "tt" => self.inline(node, CODE),
            "sup" => self.inline(node, SUP),
            "sub" => self.inline(node, SUB),
            "s" | "strike" | "del" => self.inline(node, STRIKE),
            "u" | "ins" => self.inline(node, UNDERLINE),
            "a" => {
                let old = self.href.take();
                self.href = node.attr("href").and_then(|h| (self.resolve.link)(&h));
                self.children(node);
                self.href = old;
            }
            "p" | "div" | "section" | "article" | "main" | "header" | "footer" | "aside"
            | "figure" | "figcaption" | "address" | "center" | "dl" | "dt" | "details"
            | "summary" | "body" | "table" | "tr" | "caption" | "nav" => self.block(node),
            _ => self.children(node),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(html: &str) -> Chapter {
        parse(
            html,
            &Resolve {
                image: &|s| format!("img:{s}"),
                link: &|s| Some(s.into()),
            },
        )
    }

    #[test]
    fn blocks_and_spans() {
        let c = run(
            "<html><head><title>x</title></head><body><h2 id=top>Title</h2>\
            <p>One  <b>two</b>\n three <a href='u'>link</a>.</p>\
            <blockquote><p>Quoted</p></blockquote><ol><li>a</li><li>b</li></ol>\
            <img src='pic.png'><pre>a\n  b</pre><table><tr><td>x</td><td>y</td></tr></table></body></html>",
        );
        let kinds: Vec<_> = c.blocks.iter().map(|b| b.k).collect();
        assert_eq!(kinds, ["h2", "p", "p", "p", "p", "img", "pre", "p"]);
        assert_eq!(c.anchors["top"], 0);
        assert_eq!(c.blocks[1].text(), "One two three link.");
        assert_eq!(
            c.blocks[1].s[1],
            Span {
                t: "two".into(),
                f: BOLD,
                a: None
            }
        );
        assert_eq!(c.blocks[1].s[3].a.as_deref(), Some("u"));
        assert!(c.blocks[2].q && c.blocks[2].indent == 1);
        assert_eq!(c.blocks[4].text(), "2. b");
        assert_eq!(c.blocks[5].src.as_deref(), Some("img:pic.png"));
        assert_eq!(c.blocks[6].text(), "a\n  b");
        assert_eq!(c.blocks[7].text(), "x │ y");
    }
}
