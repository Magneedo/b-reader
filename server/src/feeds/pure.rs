//! Foreign HTML the way it is stored: known tags, harmless attributes, whole
//! addresses. The same text has to give the same result for ever, because an
//! article counts as changed when it does not.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::OnceLock;

use crate::dom::{self, Dom, NONE};
use crate::{add, clean};

/// Tags that stay. Others go and leave what they hold.
const TAGS: &[&str] = &[
    "a",
    "abbr",
    "acronym",
    "address",
    "article",
    "aside",
    "audio",
    "b",
    "bdi",
    "bdo",
    "big",
    "blink",
    "blockquote",
    "br",
    "button",
    "canvas",
    "caption",
    "center",
    "cite",
    "code",
    "col",
    "colgroup",
    "data",
    "datalist",
    "dd",
    "del",
    "details",
    "dfn",
    "dialog",
    "dir",
    "div",
    "dl",
    "dt",
    "em",
    "fieldset",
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
    "hgroup",
    "hr",
    "i",
    "iframe",
    "img",
    "ins",
    "kbd",
    "label",
    "legend",
    "li",
    "main",
    "mark",
    "marquee",
    "menu",
    "meter",
    "nav",
    "nobr",
    "noframes",
    "ol",
    "optgroup",
    "option",
    "output",
    "p",
    "picture",
    "pre",
    "progress",
    "q",
    "rb",
    "rp",
    "rt",
    "rtc",
    "ruby",
    "s",
    "samp",
    "search",
    "section",
    "select",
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
    "textarea",
    "tfoot",
    "th",
    "thead",
    "time",
    "tr",
    "track",
    "tt",
    "u",
    "ul",
    "var",
    "video",
    "wbr",
    "xmp", //
    "maction",
    "math",
    "menclose",
    "merror",
    "mfenced",
    "mfrac",
    "mi",
    "mmultiscripts",
    "mn",
    "mo",
    "mover",
    "mpadded",
    "mphantom",
    "mprescripts",
    "mroot",
    "mrow",
    "ms",
    "mspace",
    "msqrt",
    "msub",
    "msubsup",
    "msup",
    "mtable",
    "mtd",
    "mtext",
    "mtr",
    "munder",
    "munderover",
];

/// Gone with all they hold.
const DROPPED: &[&str] = &["script", "style", "svg", "template"];

/// What is only text to a browser, tags and all. Within a formula it is a tag
/// like any other, until somebody takes the formula away.
const RAW: &[&str] = &["iframe", "noframes", "textarea", "xmp"];

const VOID: &[&str] = &["br", "col", "hr", "img", "source", "track", "wbr"];

/// Harmless on every tag.
const COMMON: &[&str] =
    &["dir", "draggable", "hidden", "lang", "role", "title", "displaystyle", "mathsize", "scriptlevel"];

/// Attributes and the tags they mean something on.
const OWN: &[(&str, &str)] = &[
    ("abbr rowspan scope", "td th"),
    ("align", "caption col colgroup div hr iframe img mtable p table tbody td tfoot th thead tr"),
    ("allowfullscreen frameborder marginheight marginwidth scrolling", "iframe"),
    ("alt vspace hspace", "img"),
    ("behavior direction hspace scrollamount scrolldelay truespeed vspace", "marquee"),
    ("border", "img table"),
    ("cellpadding cellspacing rules summary", "table"),
    ("char charoff", "tbody"),
    ("cite", "blockquote del ins q"),
    ("clear", "br"),
    ("cols maxlength minlength placeholder readonly rows", "textarea"),
    ("colspan headers", "td"),
    ("colspan", "th"),
    ("controlslist muted", "audio video"),
    ("datetime", "del ins time"),
    ("default kind srclang", "track"),
    ("disabled", "button fieldset optgroup option select textarea"),
    ("height", "canvas img marquee mpadded mspace source td th video"),
    ("high low min optimum", "meter"),
    ("href hreflang", "a"),
    ("label", "optgroup option track"),
    ("longdesc", "iframe img"),
    ("loop", "audio marquee video"),
    ("max", "meter progress"),
    ("media", "source"),
    ("multiple", "select"),
    ("noshade", "hr"),
    ("open", "details mfenced"),
    ("playsinline poster", "video"),
    ("reversed start", "ol"),
    ("selected", "option"),
    ("size", "hr select"),
    ("span", "col colgroup"),
    ("src", "audio iframe img source track video"),
    ("type", "a li ol source ul"),
    ("valign", "col colgroup tbody td tfoot th thead tr"),
    ("value", "data li meter option progress"),
    ("width", "canvas col colgroup hr img marquee mpadded mspace mtable pre source table td th video"),
    ("wrap", "pre textarea"),
    // Formulas
    ("accent", "mo mover munderover"),
    ("accentunder", "munder munderover"),
    ("actiontype selection", "maction"),
    ("close separators", "mfenced"),
    ("columnalign rowalign", "mtable mtd mtr"),
    ("columnlines columnspacing frame framespacing rowlines rowspacing", "mtable"),
    ("columnspan rowspan", "mtd"),
    ("denomalign linethickness numalign", "mfrac"),
    ("depth", "mpadded mspace"),
    ("display", "math"),
    ("fence form largeop maxsize minsize movablelimits rspace separator stretchy symmetric", "mo"),
    ("lspace", "mo mpadded"),
    ("mathvariant", "mi"),
    ("notation", "menclose"),
    ("subscriptshift", "mmultiscripts msubsup"),
    ("superscriptshift", "mmultiscripts msubsup msup"),
    ("voffset", "mpadded"),
];

/// Notes of site scripts that mean nothing here.
const NOTES: &[&str] =
    &["data-auto-leave-validation", "data-leave-validation", "data-no-leave-validation", "data-original"];

/// What players and embedded pages may do.
const PLAYER: &[(&str, &str)] = &[("controls", "controls"), ("preload", "none")];
const FRAME: &[(&str, &str)] = &[
    ("allow", "accelerometer; clipboard-write; encrypted-media; gyroscope; picture-in-picture; web-share"),
    ("sandbox", "allow-scripts allow-same-origin"),
    ("allowfullscreen", "allowfullscreen"),
];

/// Cleans foreign HTML; `base` completes its addresses.
pub fn pure(html: &str, base: &str) -> String {
    let html = trim(html);
    if html.is_empty() {
        return String::new();
    }
    let text = format!("<!DOCTYPE html><body>{html}");
    let dom = dom::parse(&text);
    let Some(top) = dom.find(0, "body") else { return String::new() };
    write(&dom, top, base)
}

/// What is stored, for a page of ours: as `pure`, but without what a browser
/// reads by other rules than these, and links only lead to places.
pub fn shown(html: &str, base: &str) -> String {
    const ODD: &[&str] = &["button", "canvas", "datalist", "dialog", "noframes", "select", "textarea", "xmp"];
    let html = pure(html, base);
    let mut dom = dom::parse(&html);
    let all: Vec<u32> = dom.descendants(0).collect();
    for i in all {
        if ODD.contains(&dom.name(i)) {
            dom.nodes[i as usize].name = "span".into();
        }
        for key in ["href", "src", "poster"] {
            let good = |to: &str| clean::harmless(to) || key != "href" && to.starts_with("data:image/");
            if dom.attr(i, key).is_some_and(|to| !good(to)) {
                dom.drop_attr(i, key);
            }
        }
    }
    dom.find(0, "body").map_or(String::new(), |top| write(&dom, top, ""))
}

/// The same for what is already a tree: everything in `top`.
pub fn write(dom: &Dom, top: u32, base: &str) -> String {
    let stays =
        |node: &dom::Node| TAGS.contains(&&*node.name) && !(node.foreign && RAW.contains(&&*node.name));
    let mut out = String::new();
    let mut at = dom.node(top).first;
    while at != NONE {
        let node = dom.node(at);
        let name = &*node.name;
        let mut inside = node.first != NONE && !DROPPED.contains(&name);
        if name.is_empty() {
            quote(&mut out, &node.text, false);
        } else if stays(node) {
            start(&mut out, dom, at, base);
            inside &= name != "iframe";
        }
        if inside {
            at = node.first;
            continue;
        }
        // Up to the next thing, closing what ends on the way.
        loop {
            let node = dom.node(at);
            if stays(node) && !VOID.contains(&&*node.name) {
                out.push_str("</");
                out.push_str(&node.name);
                out.push('>');
            }
            at = node.next;
            if at != NONE || node.parent == top {
                break;
            }
            at = node.parent;
        }
    }
    out
}

/// Quotes and the like in a name are allowed, but not everybody reads them so.
fn is_name(key: &str) -> bool {
    key.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b) || b >= 0x80)
}

fn start(out: &mut String, dom: &Dom, at: u32, base: &str) {
    let name = dom.name(at);
    let on = |list: &str, word: &str| list.split(' ').any(|w| w == word);
    let mine =
        |key: &str| COMMON.contains(&key) || OWN.iter().any(|(keys, tags)| on(keys, key) && on(tags, name));
    let mut all: Vec<(&str, Cow<str>)> = vec![];
    let mut later: Vec<(&str, Cow<str>)> = vec![];
    for (key, value) in dom.attrs(at) {
        let key = &**key;
        if key == "id" {
            later.insert(0, ("data-sanitized-id", value.as_ref().into()));
        } else if key == "class" {
            later.push(("data-sanitized-class", value.as_ref().into()));
        } else if NOTES.contains(&key) {
        } else if matches!(key, "href" | "src" | "cite" | "poster" | "longdesc") && mine(key) {
            all.push((key, address(name, key, value, base).into()));
        } else if (key.starts_with("data-") || key.starts_with("aria-")) && is_name(key) || mine(key) {
            all.push((key, value.as_ref().into()));
        }
    }
    let more = match name {
        "audio" | "video" => PLAYER,
        "iframe" => FRAME,
        _ => &[],
    };
    for (key, value) in later.into_iter().chain(more.iter().map(|m| (m.0, m.1.into()))) {
        match all.iter_mut().find(|a| a.0 == key) {
            Some(one) => one.1 = value,
            None => all.push((key, value)),
        }
    }
    out.push('<');
    out.push_str(name);
    for (key, value) in all {
        out.push(' ');
        out.push_str(key);
        out.push_str("=\"");
        quote(out, &value, true);
        out.push('"');
    }
    out.push('>');
}

/// An element with its tags as they came, except for what is in `not`.
pub fn outer(out: &mut String, dom: &Dom, top: u32, not: &HashSet<u32>, xml: bool) {
    let node = dom.node(top);
    let name = &*node.name;
    if not.contains(&top) {
        return;
    }
    if name.is_empty() {
        let parent = if node.parent == NONE { "" } else { dom.name(node.parent) };
        let raw = !xml && matches!(parent, "script" | "style" | "iframe" | "noscript" | "noembed" | "xmp");
        return if raw { out.push_str(&node.text) } else { quote(out, &node.text, false) };
    }
    out.push('<');
    out.push_str(name);
    for (key, value) in dom.attrs(top) {
        out.push(' ');
        out.push_str(key);
        out.push_str("=\"");
        quote(out, value, true);
        out.push('"');
    }
    out.push('>');
    dom.children(top).for_each(|i| outer(out, dom, i, not, xml));
    if xml
        || !matches!(
            name,
            "area"
                | "base"
                | "br"
                | "col"
                | "embed"
                | "hr"
                | "img"
                | "input"
                | "link"
                | "meta"
                | "source"
                | "track"
                | "wbr"
        )
    {
        out.push_str("</");
        out.push_str(name);
        out.push('>');
    }
}

/// Text as HTML writes it, for between tags or for an attribute.
fn quote(out: &mut String, text: &str, attribute: bool) {
    let odd: &[char] = if attribute { &['&', '"'] } else { &['&', '<', '>'] };
    let mut rest = text;
    while let Some(at) = rest.find(odd) {
        out.push_str(&rest[..at]);
        out.push_str(match rest.as_bytes()[at] {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            _ => "&quot;",
        });
        rest = &rest[at + 1..];
    }
    out.push_str(rest);
}

/// Text between tags: quotes stay as they are.
pub fn text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    quote(&mut out, text, false);
    out
}

/// Cuts white space the way the old programs do: no Unicode kinds of it.
pub fn trim(text: &str) -> &str {
    text.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0b'])
}

// --------------------------------------------------------------- addresses

/// Sites that all speak HTTPS, whatever their old links say.
const SECURE: &str = "blogger.com creativecommons.org dailymotion.com debian.org facebook.com feedburner.com fsf.org \
    fsfe.org github.com gitlab.com gnu.org google.com gravatar.com gstatic.com kernel.org lwn.net tumblr.com \
    twitter.com vimeo.com wikipedia.org wordpress.com youtube.com";

/// More of them, from the owner's list `force-https.txt`.
pub static ALSO_SECURE: OnceLock<String> = OnceLock::new();

/// An address in an attribute, made whole and harmless.
fn address(tag: &str, key: &str, value: &str, base: &str) -> String {
    let url = whole(value, base).unwrap_or_else(|| value.to_string());
    let picture = matches!((tag, key), ("img", "src") | ("video", "poster"));
    let start = url.get(..11).unwrap_or("").to_ascii_lowercase();
    if picture && start == "data:image/" { url } else { safe(url) }
}

/// Takes the power from addresses that run something, and leads to HTTPS where
/// that is known to work.
pub fn safe(url: String) -> String {
    let scheme = url.split([':', '/', '?', '#']).next().unwrap_or("");
    if scheme.len() < url.len()
        && url.as_bytes()[scheme.len()] == b':'
        && ["javascript", "data", "vbscript"].iter().any(|s| scheme.eq_ignore_ascii_case(s))
    {
        return format!("unsafe:{url}");
    }
    let Some(rest) = url.strip_prefix("http://") else { return url };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("").rsplit('@').next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("").trim_matches('.').to_ascii_lowercase();
    let known = |list: &str| {
        let mut names = list.split_whitespace();
        names.any(|n| host.strip_suffix(n).is_some_and(|before| before.is_empty() || before.ends_with('.')))
    };
    if known(SECURE) || ALSO_SECURE.get().is_some_and(|l| known(l)) { format!("https://{rest}") } else { url }
}

/// An address taken apart, as it is written.
#[derive(Clone, Copy)]
struct Parts<'a> {
    scheme: Option<&'a str>,
    place: Option<&'a str>,
    path: &'a str,
    query: Option<&'a str>,
    mark: Option<&'a str>,
}

fn parts(text: &str) -> Option<Parts<'_>> {
    let split = |text: &'_ str, by: char| -> (usize, bool) {
        text.find(by).map_or((text.len(), false), |at| (at, true))
    };
    let (end, found) = split(text, '#');
    let (rest, mark) = (&text[..end], found.then(|| &text[end + 1..]));
    let (end, found) = split(rest, '?');
    let (rest, query) = (&rest[..end], found.then(|| &rest[end + 1..]));
    let (scheme, rest) = match rest.find([':', '/']) {
        Some(at) if at > 0 && rest.as_bytes()[at] == b':' => (Some(&rest[..at]), &rest[at + 1..]),
        _ => (None, rest),
    };
    let fine = |s: &str| {
        s.as_bytes()[0].is_ascii_alphabetic()
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
    };
    if !scheme.is_none_or(fine) {
        return None;
    }
    let (place, path) = match rest.strip_prefix("//") {
        Some(rest) => {
            let end = split(rest, '/').0;
            (Some(&rest[..end]), &rest[end..])
        }
        None => (None, rest),
    };
    Some(Parts { scheme, place, path, query, mark })
}

/// Completes an address and writes it the one way that RFC 3986 calls normal.
pub fn whole(link: &str, base: &str) -> Option<String> {
    let mut link = parts(link.trim_matches([' ', '\t', '\n', '\x0c', '\r']))?;
    let joined;
    if link.scheme.is_none() {
        let base = parts(base).filter(|b| b.scheme.is_some())?;
        link.scheme = base.scheme;
        if link.place.is_none() {
            link.place = base.place;
            if link.path.is_empty() {
                (link.path, link.query) = (base.path, link.query.or(base.query));
            } else if !link.path.starts_with('/') {
                let folder = &base.path[..base.path.rfind('/').map_or(0, |at| at + 1)];
                let root = if folder.is_empty() && base.place.is_some() { "/" } else { folder };
                joined = format!("{root}{}", link.path);
                link.path = &joined;
            }
        }
    }
    let scheme = link.scheme?.to_ascii_lowercase();
    let mut out = format!("{scheme}:");
    if let Some(place) = link.place {
        let (user, host) = place.rsplit_once('@').map_or((None, place), |(u, h)| (Some(u), h));
        let colon = host.rfind(':').filter(|at| !host[*at..].contains(']'));
        let (host, port) = colon.map_or((host, ""), |at| (&host[..at], &host[at + 1..]));
        if !port.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        out.push_str("//");
        if let Some(user) = user {
            tidy(&mut out, user, "!$&'()*+,;=:");
            out.push('@');
        }
        let brackets = if host.starts_with('[') { "[]:" } else { "" };
        tidy(&mut out, &host.to_lowercase(), &format!("!$&'()*+,;={brackets}"));
        let usual = matches!((&*scheme, port), ("http", "80") | ("https", "443") | (_, ""));
        if !usual {
            out.push(':');
            out.push_str(port);
        }
    }
    let mut path = String::new();
    tidy(&mut path, link.path, "!$&'()*+,;=@:/");
    if path.contains("/.") {
        path = steps(&path);
    }
    if path.is_empty() && link.place.is_some_and(|p| !p.is_empty()) && scheme.starts_with("http") {
        path.push('/');
    }
    out.push_str(&path);
    for (mark, part) in [('?', link.query), ('#', link.mark)] {
        if let Some(part) = part {
            out.push(mark);
            tidy(&mut out, part, "!$&'()*+,;=:@/?");
        }
    }
    Some(out)
}

/// Percent signs where they are needed and nowhere else.
fn tidy(out: &mut String, text: &str, also: &str) {
    let b = text.as_bytes();
    let hex = |at: usize| b.get(at).and_then(|b| (*b as char).to_digit(16));
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-.~".contains(&b);
    let mut at = 0;
    while at < b.len() {
        let c = b[at];
        at += 1;
        if c == b'%'
            && let (Some(high), Some(low)) = (hex(at), hex(at + 1))
        {
            let byte = (high * 16 + low) as u8;
            if plain(byte) {
                out.push(byte as char)
            } else {
                add!(out, "%{byte:02X}")
            }
            at += 2;
        } else if plain(c) || c == b'_' || also.as_bytes().contains(&c) {
            out.push(c as char);
        } else {
            add!(out, "%{c:02X}");
        }
    }
}

/// Resolves "." and "..".
fn steps(path: &str) -> String {
    let Some(rest) = path.strip_prefix('/') else { return path.to_string() };
    let mut out: Vec<&str> = vec![];
    let mut open = false;
    for part in rest.split('/') {
        open = part == "." || part == "..";
        match part {
            "." => {}
            ".." => _ = out.pop(),
            part => out.push(part),
        }
    }
    let end = if open && !out.is_empty() { "/" } else { "" };
    format!("/{}{end}", out.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "https://base.example/a/b?q#f";

    /// What stands in databases was written by the old program, so these are its answers.
    #[test]
    fn cleans() {
        for (html, want) in [
            (
                " a <b title=\"x<y>&quot;'z&amp;\">b</b> \"q\" &amp;nbsp; &lt;\n",
                "a <b title=\"x<y>&quot;'z&amp;\">b</b> \"q\" &amp;nbsp; &lt;",
            ),
            ("<pre>\nfirst</pre><p style=x>a<p>b<br/>", "<pre>first</pre><p>a</p><p>b<br></p>"),
            (
                "<iframe src=//v.example/1 width=5 allowfullscreen></iframe>",
                "<iframe src=\"https://v.example/1\" allowfullscreen=\"allowfullscreen\" allow=\"accelerometer; \
                 clipboard-write; encrypted-media; gyroscope; picture-in-picture; web-share\" \
                 sandbox=\"allow-scripts allow-same-origin\"></iframe>",
            ),
            (
                "<audio src=a.mp3 class='k l' id=x controls data-original=1></audio>",
                "<audio src=\"https://base.example/a/a.mp3\" data-sanitized-id=\"x\" data-sanitized-class=\"k l\" \
                 controls=\"controls\" preload=\"none\"></audio>",
            ),
            (
                "<img src='a b.png' srcset='x 2x' onerror=1 alt='\"' data-x><img src='data:image/png;base64,AA'>",
                "<img src=\"https://base.example/a/a%20b.png\" alt=\"&quot;\" data-x=\"\">\
                 <img src=\"data:image/png;base64,AA\">",
            ),
            ("<img src='data:text/html,x'>", "<img src=\"unsafe:data:text/html,x\">"),
            (
                "<svg><path></svg><math><mi mathvariant=bold>x</math>",
                "<math><mi mathvariant=\"bold\">x</mi></math>",
            ),
            ("<!--c-->x<script>s</script><body class=q>z</body><form><input>in</form></div>w", "xzinw"),
            ("<font>It's & <b>x</b></font>", "It's &amp; <b>x</b>"),
        ] {
            assert_eq!(pure(html, BASE), want, "{html}");
        }
        assert_eq!(pure("<a href=x>y</a>", ""), "<a href=\"x\">y</a>");
        // What only a formula keeps from being text goes, and so do odd names.
        for raw in RAW {
            let html = format!("<math><mtext><{raw}><a title='</{raw}><img src=x onerror=y>'>z</a></{raw}>");
            assert!(!pure(&html, BASE).contains(&format!("<{raw}")), "{raw}");
        }
        assert_eq!(pure("<p data-a\"b=1 data-<i=2 data-ok=3>x</p>", BASE), "<p data-ok=\"3\">x</p>");
        assert!(pure(&"<b><i>".repeat(100_000), "").len() > 1000);
    }

    #[test]
    fn shows() {
        for (html, want) in [
            // Browsers read <xmp> in here as text up to its end, wherever that stands.
            (
                "<math><mi><xmp><a title='</xmp><form action=/x><button>b'>t</a></xmp></mi></math>",
                "<math><mi><a title=\"</xmp><form action=/x><button>b\">t</a></mi></math>",
            ),
            (
                "<textarea><b>x</b></textarea><button>y</button>",
                "<span>&lt;b&gt;x&lt;/b&gt;</span><span>y</span>",
            ),
            ("<a href='java\nscript:x()'>a</a><a href='\u{1}javascript:x()'>b</a>", "<a>a</a><a>b</a>"),
            ("<a href='jAvascript:x()'>a</a><img src='x:y'>", "<a>a</a><img>"),
            (
                "<a href=c>a</a><a href='mailto:a@b.c'>b</a>",
                "<a href=\"https://base.example/a/c\">a</a><a href=\"mailto:a@b.c\">b</a>",
            ),
            ("<img src='data:image/png;base64,AA'>", "<img src=\"data:image/png;base64,AA\">"),
        ] {
            assert_eq!(shown(html, BASE), want, "{html}");
        }
    }

    #[test]
    fn addresses() {
        for (link, want) in [
            ("", "https://base.example/a/b?q"),
            ("#x", "https://base.example/a/b?q#x"),
            ("?z=ä&b=[1]", "https://base.example/a/b?z=%C3%A4&b=%5B1%5D"),
            ("../c/./d%41%7e%2f%5f%zz", "https://base.example/c/dA~%2F%5F%25zz"),
            ("HTTP://User:Pw@EXAMPLE.org:80", "http://User:Pw@example.org/"),
            ("https://x.example/a%20b/ü?x=%2B|&y={z} ", "https://x.example/a%20b/%C3%BC?x=%2B%7C&y=%7Bz%7D"),
            ("//h.example", "https://h.example/"),
            ("ftp://f/x/../y", "ftp://f/y"),
            ("http://[::1]:8080/.x/..", "http://[::1]:8080/"),
            ("mailto:a@b.c?subject=x y", "mailto:a@b.c?subject=x%20y"),
            ("http:///x", "http:///x"),
        ] {
            assert_eq!(whole(link, BASE).as_deref(), Some(want), "{link}");
        }
        assert_eq!(whole("x", ""), None);
        assert_eq!(whole("not this: x", BASE), None);
        let https = |url: &str| safe(url.to_string());
        assert_eq!(https("http://www.youtube.com:80/x"), "https://www.youtube.com:80/x");
        assert_eq!(https("http://notyoutube.com/"), "http://notyoutube.com/");
        assert_eq!(https("JavaScript:x"), "unsafe:JavaScript:x");
    }
}
