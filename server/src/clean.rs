//! Foreign HTML made safe to show: known tags and attributes stay, everything
//! that runs, loads behind the reader's back or covers the page goes.

use crate::dom::{self, NONE};
use crate::html::esc;

pub struct Rules<'a> {
    /// Where a link leads; None leaves only its text.
    pub link: &'a dyn Fn(&str) -> Option<String>,
    /// Where a picture, sound or film comes from; None drops it.
    pub media: &'a dyn Fn(&str) -> Option<String>,
    /// Keep the sender's CSS. Only for pages in a frame of their own.
    pub style: bool,
    /// Keep embedded players, without rights on this page.
    pub frames: bool,
}

/// Gone with all they hold.
const DROPPED: &[&str] = &[
    "applet", "base", "button", "canvas", "datalist", "embed", "frame", "frameset", "head", "iframe",
    "input", "link", "math", "meta", "noframes", "object", "option", "param", "script", "select", "style",
    "svg", "template", "textarea", "title",
];

const KEPT: &[&str] = &[
    "a",
    "abbr",
    "address",
    "article",
    "aside",
    "audio",
    "b",
    "bdi",
    "bdo",
    "big",
    "blockquote",
    "br",
    "caption",
    "center",
    "cite",
    "code",
    "col",
    "colgroup",
    "dd",
    "del",
    "details",
    "dfn",
    "div",
    "dl",
    "dt",
    "em",
    "figcaption",
    "figure",
    "footer",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "i",
    "img",
    "ins",
    "kbd",
    "li",
    "main",
    "mark",
    "ol",
    "p",
    "picture",
    "pre",
    "q",
    "rp",
    "rt",
    "ruby",
    "s",
    "samp",
    "section",
    "small",
    "source",
    "span",
    "strike",
    "strong",
    "sub",
    "summary",
    "sup",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "time",
    "tr",
    "tt",
    "u",
    "ul",
    "var",
    "video",
    "wbr",
];

const VOID: &[&str] = &["br", "col", "hr", "img", "source", "wbr"];

/// Harmless on every tag.
const PLAIN: &[&str] = &[
    "align", "alt", "cite", "colspan", "datetime", "dir", "headers", "height", "lang", "open", "reversed",
    "rowspan", "scope", "span", "start", "title", "valign", "value", "width",
];

/// And these where the sender's CSS counts.
const LOOKS: &[&str] =
    &["bgcolor", "border", "cellpadding", "cellspacing", "class", "color", "face", "id", "size", "style"];

pub fn clean(html: &str, rules: &Rules) -> String {
    let dom = dom::parse(html);
    let mut out = String::with_capacity(html.len());
    let mut at = 0;
    loop {
        let node = dom.node(at);
        let name: &str = &node.name;
        let mut inside = node.first != NONE;
        if name.is_empty() {
            out.push_str(&esc(&node.text).to_string());
        } else if name == "style" && rules.style {
            // The parser keeps the text raw, so it cannot end the element early.
            out.push_str(&format!("<style>{}</style>", dom.text(at)));
            inside = false;
        } else if name == "iframe" && rules.frames {
            let src = dom.attr(at, "src").and_then(|s| (rules.media)(s));
            if let Some(src) = src.filter(|s| s.starts_with("https:")) {
                out.push_str(&format!(
                    "<iframe src=\"{}\" sandbox=\"allow-scripts allow-same-origin allow-popups\" \
                     loading=\"lazy\" referrerpolicy=\"strict-origin\" allowfullscreen></iframe>",
                    esc(&src)
                ));
            }
            inside = false;
        } else if DROPPED.contains(&name) && !(name == "head" && rules.style) {
            inside = false;
        } else if keeps(name, rules) {
            inside &= open(&dom, at, rules, &mut out);
        }
        if inside {
            at = node.first;
            continue;
        }
        // Up to the next thing, closing what ends on the way.
        loop {
            if at == 0 {
                return out;
            }
            let node = dom.node(at);
            let name = &*node.name;
            if keeps(name, rules) && !VOID.contains(&name) {
                out.push_str(&format!("</{name}>"));
            }
            if node.next != NONE {
                at = node.next;
                break;
            }
            at = node.parent;
        }
    }
}

fn keeps(name: &str, rules: &Rules) -> bool {
    KEPT.contains(&name) || rules.style && name == "font"
}

/// Writes the start tag; false when nothing of the content should follow.
fn open(dom: &dom::Dom, at: u32, rules: &Rules, out: &mut String) -> bool {
    let name = dom.name(at);
    let from = out.len();
    out.push('<');
    out.push_str(name);
    let mut set = |name: &str, value: &str| {
        out.push_str(&format!(" {name}=\"{}\"", esc(value)));
    };
    let mut source = false;
    for (key, value) in dom.attrs(at) {
        match (&**key, name) {
            ("href", "a") => {
                if let Some(to) = (rules.link)(value) {
                    set("href", &to);
                    set("target", "_blank");
                    set("rel", "noopener noreferrer");
                }
            }
            ("src", "img" | "audio" | "video" | "source") | ("poster", "video") => {
                if let Some(to) = (rules.media)(value) {
                    set(key, &to);
                    source |= &**key == "src";
                }
            }
            ("srcset", "img" | "source") => {
                let list: Vec<String> = candidates(value)
                    .filter_map(|(url, size)| Some(format!("{} {size}", (rules.media)(url)?)))
                    .collect();
                if !list.is_empty() {
                    set("srcset", &list.join(", "));
                    source = true;
                }
            }
            ("sizes" | "type" | "media", "img" | "source" | "ol") => set(key, value),
            (key, _) if PLAIN.contains(&key) || rules.style && LOOKS.contains(&key) => set(key, value),
            _ => {}
        }
    }
    match name {
        "img" if !source => {
            out.truncate(from);
            return false;
        }
        "img" => out.push_str(" loading=\"lazy\" referrerpolicy=\"no-referrer\""),
        "audio" | "video" => out.push_str(" controls preload=\"none\""),
        _ => {}
    }
    out.push('>');
    true
}

/// "a.png 1x, b.png 2x"; addresses may hold commas themselves.
fn candidates(list: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut rest = list;
    std::iter::from_fn(move || {
        rest = rest.trim_start_matches([' ', ',', '\n', '\t', '\r']);
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let (url, after) = rest.split_at(end);
        if url.is_empty() {
            return None;
        }
        if let Some(url) = url.strip_suffix(',') {
            rest = after;
            return Some((url, ""));
        }
        let end = after.find(',').unwrap_or(after.len());
        rest = &after[end..];
        Some((url, after[..end].trim()))
    })
}

/// Links that lead somewhere a reader can go.
pub fn harmless(url: &str) -> bool {
    let url = url.trim_start().to_ascii_lowercase();
    ["http://", "https://", "mailto:", "tel:", "magnet:"].iter().any(|s| url.starts_with(s))
}

/// The bare words of a piece of HTML.
pub fn words(html: &str) -> String {
    if !html.contains(['<', '&']) {
        return crate::util::squeeze(html);
    }
    let dom = dom::parse(html);
    let mut out = String::new();
    let mut hidden = NONE;
    for i in dom.descendants(0) {
        let node = dom.node(i);
        if hidden != NONE && dom.node(i).parent == hidden {
            continue;
        }
        if DROPPED.contains(&&*node.name) && node.name != "head" {
            hidden = i;
        } else if node.name.is_empty() {
            out.push_str(&node.text);
        } else if !matches!(
            &*node.name,
            "a" | "b" | "i" | "em" | "strong" | "span" | "sup" | "sub" | "code" | "u" | "small" | "font"
        ) {
            out.push(' ');
        }
    }
    crate::util::squeeze(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(html: &str) -> String {
        let link = |s: &str| harmless(s).then(|| s.to_string());
        let media = |s: &str| s.starts_with("https:").then(|| s.to_string());
        clean(html, &Rules { link: &link, media: &media, style: false, frames: true })
    }

    #[test]
    fn cleans() {
        for (html, want) in [
            ("<p onclick=x style=y>a & b<script>evil()</script><b>c", "<p>a &amp; b<b>c</b></p>"),
            ("<a href='javascript:x'>l</a>", "<a>l</a>"),
            (
                "<a href='http://a/?b&c'>l</a>",
                "<a href=\"http://a/?b&amp;c\" target=\"_blank\" rel=\"noopener noreferrer\">l</a>",
            ),
            ("<img src=x onerror=y>z", "z"),
            (
                "<img src='https://a/b' alt='\"><script>'>",
                "<img src=\"https://a/b\" alt=\"&quot;&gt;&lt;script&gt;\" loading=\"lazy\" referrerpolicy=\"no-referrer\">",
            ),
            ("<svg><script>x</script></svg><form><input>t</form>", "t"),
            ("<nav>x</nav><custom-tag>y</custom-tag>", "xy"),
            (
                "<iframe src='https://v/1'>no</iframe><iframe src='http://v'></iframe>",
                "<iframe src=\"https://v/1\" sandbox=\"allow-scripts allow-same-origin allow-popups\" loading=\"lazy\" referrerpolicy=\"strict-origin\" allowfullscreen></iframe>",
            ),
            (
                "<img srcset='https://a/1,2 1x, https://a/3 2x, http://b 3x'>",
                "<img srcset=\"https://a/1,2 1x, https://a/3 2x\" loading=\"lazy\" referrerpolicy=\"no-referrer\">",
            ),
            ("<style>p{}</style><title>t</title>x", "x"),
        ] {
            assert_eq!(feed(html), want, "{html}");
        }
        assert_eq!(words("<style>p{}</style><p>a<b>b</b><p>c&amp;d<script>x</script>"), "ab c&d");
        let deep = "<div>".repeat(100_000);
        assert!(feed(&deep).len() > 100_000);
    }
}
