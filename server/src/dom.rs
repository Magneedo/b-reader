//! A small HTML parser: the HTML standard's tree building, without scripting,
//! forms, framesets or quirks nobody's articles and books depend on.

use std::borrow::Cow;

pub const NONE: u32 = u32::MAX;
const DEEPEST: usize = 512;
/// Elements and attributes of a document; what follows is left out. A node takes
/// 80 bytes, and "<b>" only three.
const MOST: usize = 1 << 19;
type Text<'a> = Cow<'a, str>;

/// `name` is empty for a run of text and "#root" for the document.
pub struct Node<'a> {
    pub name: Text<'a>,
    pub text: Text<'a>,
    attrs: (u32, u32),
    pub parent: u32,
    pub first: u32,
    pub last: u32,
    pub next: u32,
    pub prev: u32,
    /// Inside <svg> or <math>.
    pub foreign: bool,
}

pub struct Dom<'a> {
    pub nodes: Vec<Node<'a>>,
    attrs: Vec<(Text<'a>, Text<'a>)>,
}

impl<'a> Dom<'a> {
    pub fn node(&self, i: u32) -> &Node<'a> {
        &self.nodes[i as usize]
    }

    pub fn name(&self, i: u32) -> &str {
        &self.nodes[i as usize].name
    }

    pub fn attrs(&self, i: u32) -> &[(Text<'a>, Text<'a>)] {
        let (from, to) = self.node(i).attrs;
        &self.attrs[from as usize..to as usize]
    }

    pub fn attr(&self, i: u32, name: &str) -> Option<&str> {
        let mut attrs = self.attrs(i).iter();
        attrs.find(|a| a.0 == name).map(|a| &*a.1)
    }

    pub fn set_attr(&mut self, i: u32, name: &'a str, value: String) {
        let mut attrs = self.attrs(i).to_vec();
        attrs.retain(|a| a.0 != name);
        attrs.push((name.into(), value.into()));
        let from = self.attrs.len() as u32;
        self.attrs.extend(attrs);
        self.nodes[i as usize].attrs = (from, self.attrs.len() as u32);
    }

    pub fn drop_attr(&mut self, i: u32, name: &str) {
        let mut attrs = self.attrs(i).to_vec();
        attrs.retain(|a| a.0 != name);
        let from = self.attrs.len() as u32;
        self.attrs.extend(attrs);
        self.nodes[i as usize].attrs = (from, self.attrs.len() as u32);
    }

    pub fn children(&self, i: u32) -> impl Iterator<Item = u32> + '_ {
        let mut at = self.node(i).first;
        std::iter::from_fn(move || {
            let now = at;
            (now != NONE).then(|| {
                at = self.node(now).next;
                now
            })
        })
    }

    /// The node after `i` in document order within `top`, going into `i`
    /// when `inside`.
    pub fn following(&self, mut i: u32, top: u32, inside: bool) -> Option<u32> {
        if inside && self.node(i).first != NONE {
            return Some(self.node(i).first);
        }
        while i != top {
            if self.node(i).next != NONE {
                return Some(self.node(i).next);
            }
            i = self.node(i).parent;
        }
        None
    }

    pub fn descendants(&self, top: u32) -> impl Iterator<Item = u32> + '_ {
        let mut at = Some(top);
        std::iter::from_fn(move || {
            at = self.following(at?, top, true);
            at
        })
    }

    pub fn text(&self, top: u32) -> String {
        let mut out = String::from(&*self.node(top).text);
        for i in self.descendants(top) {
            out.push_str(&self.node(i).text);
        }
        out
    }

    /// The first element called `name` below `top`.
    pub fn find(&self, top: u32, name: &str) -> Option<u32> {
        self.descendants(top).find(|&i| self.name(i) == name)
    }

    /// How many elements called `name` enclose `i`.
    pub fn depth(&self, mut i: u32, name: &str) -> usize {
        let mut n = 0;
        while self.node(i).parent != NONE {
            i = self.node(i).parent;
            n += (self.name(i) == name) as usize;
        }
        n
    }

    pub fn detach(&mut self, i: u32) {
        let n = &mut self.nodes[i as usize];
        let (parent, prev, next) = (n.parent, n.prev, n.next);
        (n.parent, n.prev, n.next) = (NONE, NONE, NONE);
        if prev != NONE {
            self.nodes[prev as usize].next = next;
        } else if parent != NONE {
            self.nodes[parent as usize].first = next;
        }
        if next != NONE {
            self.nodes[next as usize].prev = prev;
        } else if parent != NONE {
            self.nodes[parent as usize].last = prev;
        }
    }

    /// Puts `i` into `parent`, before `before` or at the end.
    pub fn insert(&mut self, i: u32, parent: u32, before: u32) {
        self.detach(i);
        let prev = match before {
            NONE => self.node(parent).last,
            b => self.node(b).prev,
        };
        let n = &mut self.nodes[i as usize];
        (n.parent, n.prev, n.next) = (parent, prev, before);
        match prev {
            NONE => self.nodes[parent as usize].first = i,
            p => self.nodes[p as usize].next = i,
        }
        match before {
            NONE => self.nodes[parent as usize].last = i,
            b => self.nodes[b as usize].prev = i,
        }
    }

    fn add(&mut self, name: Text<'a>, text: Text<'a>, attrs: (u32, u32)) -> u32 {
        self.nodes.push(Node {
            name,
            text,
            attrs,
            parent: NONE,
            first: NONE,
            last: NONE,
            next: NONE,
            prev: NONE,
            foreign: false,
        });
        self.nodes.len() as u32 - 1
    }
}

/// Character references decoded; `attribute` applies the attribute rules.
pub fn unescape(s: &str, attribute: bool) -> Text<'_> {
    let Some(first) = s.find('&') else {
        return s.into();
    };
    let mut out = String::with_capacity(s.len());
    out.push_str(&s[..first]);
    let mut rest = &s[first..];
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        match reference(rest, attribute) {
            Some((text, used)) => {
                out.push_str(&text);
                rest = &rest[used..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out.into()
}

/// What bytes 128 to 159 mean in Windows-1252.
pub const WINDOWS: [char; 32] = [
    '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}', '\u{90}',
    '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
];

fn reference(s: &str, attribute: bool) -> Option<(Text<'static>, usize)> {
    let b = s.as_bytes();
    if b.get(1) == Some(&b'#') {
        let hex = matches!(b.get(2), Some(b'x' | b'X'));
        let from = 2 + hex as usize;
        let radix = if hex { 16 } else { 10 };
        let digits = b[from..].iter().take_while(|c| (**c as char).is_digit(radix)).count();
        if digits == 0 {
            return None;
        }
        let to = from + digits;
        let n = u32::from_str_radix(&s[from..to], radix).unwrap_or(u32::MAX);
        // Numbers 128 to 159 mean what they mean in Windows-1252.
        let c = match n {
            0 => '\u{fffd}',
            128..=159 => WINDOWS[n as usize - 128],
            n => char::from_u32(n).unwrap_or('\u{fffd}'),
        };
        let used = to + (b.get(to) == Some(&b';')) as usize;
        return Some((c.to_string().into(), used));
    }
    let len = b[1..].iter().take(32).take_while(|c| c.is_ascii_alphanumeric()).count();
    if len == 0 {
        return None;
    }
    if b.get(1 + len) == Some(&b';')
        && let Some(text) = entity(&s[1..len + 2])
    {
        return Some((text.into(), len + 2));
    }
    // Old names work without the semicolon, even with letters after them.
    let (n, text) = (2..=len.min(6)).rev().find_map(|n| Some((n, entity(&s[1..=n])?)))?;
    let next = b.get(1 + n);
    if attribute && next.is_some_and(|c| *c == b'=' || c.is_ascii_alphanumeric()) {
        return None;
    }
    Some((text.into(), 1 + n))
}

/// Sorted lines of "name characters"; names carry their semicolon.
static ENTITIES: &str = include_str!("entities.txt");

fn entity(name: &str) -> Option<&'static str> {
    if name == "NewLine;" {
        return Some("\n");
    }
    let all = ENTITIES.as_bytes();
    let (mut low, mut high) = (0, all.len());
    while low < high {
        let middle = (low + high) / 2;
        let start = all[..middle].iter().rposition(|b| *b == b'\n').map_or(0, |p| p + 1);
        let end = start + all[start..].iter().position(|b| *b == b'\n')?;
        let (key, value) = ENTITIES.get(start..end)?.split_once(' ')?;
        match key.cmp(name) {
            std::cmp::Ordering::Equal => return Some(value),
            std::cmp::Ordering::Less => low = end + 1,
            std::cmp::Ordering::Greater => high = start,
        }
    }
    None
}

fn lower(s: &str) -> Text<'_> {
    if s.bytes().any(|b| b.is_ascii_uppercase()) { s.to_ascii_lowercase().into() } else { s.into() }
}

fn is_void(n: &str) -> bool {
    matches!(
        n,
        "area"
            | "base"
            | "basefont"
            | "bgsound"
            | "br"
            | "col"
            | "embed"
            | "frame"
            | "hr"
            | "img"
            | "input"
            | "keygen"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn is_formatting(n: &str) -> bool {
    matches!(
        n,
        "a" | "b"
            | "big"
            | "code"
            | "em"
            | "font"
            | "i"
            | "nobr"
            | "s"
            | "small"
            | "strike"
            | "strong"
            | "tt"
            | "u"
    )
}

fn is_heading(n: &str) -> bool {
    matches!(n, "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
}

/// Block elements that close an open paragraph and are closed by their own tag.
fn is_block(n: &str) -> bool {
    matches!(
        n,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "center"
            | "details"
            | "dialog"
            | "dir"
            | "div"
            | "dl"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "header"
            | "hgroup"
            | "main"
            | "menu"
            | "nav"
            | "ol"
            | "search"
            | "section"
            | "summary"
            | "ul"
    )
}

fn is_special(n: &str) -> bool {
    is_block(n) && n != "dialog" && n != "search"
        || is_heading(n)
        || is_void(n)
        || matches!(
            n,
            "applet"
                | "body"
                | "button"
                | "caption"
                | "colgroup"
                | "dd"
                | "dt"
                | "form"
                | "frameset"
                | "head"
                | "html"
                | "iframe"
                | "li"
                | "listing"
                | "marquee"
                | "noembed"
                | "noframes"
                | "noscript"
                | "object"
                | "p"
                | "plaintext"
                | "pre"
                | "script"
                | "select"
                | "style"
                | "table"
                | "tbody"
                | "td"
                | "template"
                | "textarea"
                | "tfoot"
                | "th"
                | "thead"
                | "title"
                | "tr"
                | "xmp"
        )
}

/// Tags whose content is text up to their own end tag.
fn is_raw(n: &str) -> bool {
    matches!(
        n,
        "script" | "style" | "xmp" | "iframe" | "noembed" | "noframes" | "noscript" | "title" | "textarea"
    )
}

/// HTML tags that end an <svg> or <math> they appear in.
fn breaks_out(n: &str) -> bool {
    is_heading(n)
        || matches!(
            n,
            "b" | "big"
                | "blockquote"
                | "body"
                | "br"
                | "center"
                | "code"
                | "dd"
                | "div"
                | "dl"
                | "dt"
                | "em"
                | "embed"
                | "head"
                | "hr"
                | "i"
                | "img"
                | "li"
                | "listing"
                | "menu"
                | "meta"
                | "nobr"
                | "ol"
                | "p"
                | "pre"
                | "ruby"
                | "s"
                | "small"
                | "span"
                | "strong"
                | "strike"
                | "sub"
                | "sup"
                | "table"
                | "tt"
                | "u"
                | "ul"
                | "var"
        )
}

const TABLE_PARTS: [&str; 5] = ["table", "tbody", "tfoot", "thead", "tr"];

struct Builder<'a> {
    dom: Dom<'a>,
    /// Open elements, outermost first.
    open: Vec<u32>,
    /// Open formatting elements; None separates table cells and the like.
    formatting: Vec<Option<u32>>,
    head: u32,
    body: u32,
    form: u32,
    tables: usize,
    quirks: bool,
    /// Content that a table cannot hold goes in front of it.
    foster: bool,
}

pub fn parse(html: &str) -> Dom<'_> {
    let mut b = Builder::new(html.len());
    let top = b.dom.add("html".into(), "".into(), (0, 0));
    b.dom.insert(top, 0, NONE);
    b.open[0] = top;
    b.run(html);
    b.dom
}

/// XML: elements nest as written, and names lose their namespace prefix.
/// Mistakes are read as well as they can be.
pub fn parse_xml(xml: &str) -> Dom<'_> {
    xml_tree(xml, false).0
}

/// The same with whole names, for formats that mix namespaces.
pub fn parse_mixed(xml: &str) -> Dom<'_> {
    xml_tree(xml, true).0
}

/// Catalog sync prunes missing books, so it needs a complete document.
pub fn complete_xml(xml: &str) -> Option<Dom<'_>> {
    let (doc, complete) = xml_tree(xml, false);
    complete.then_some(doc)
}

fn xml_tree(xml: &str, whole: bool) -> (Dom<'_>, bool) {
    let mut b = Builder::new(xml.len());
    let mut complete = true;
    let local = |n: &str| n.rfind(':').filter(|_| !whole).map_or(0, |at| at + 1);
    let bytes = xml.as_bytes();
    let mut at = 0;
    while at < xml.len() {
        if b.dom.nodes.len() >= MOST {
            complete = false;
            break;
        }
        let rest = &xml[at..];
        let skip = |mark: &str| rest.find(mark).map_or(xml.len(), |n| at + n + mark.len());
        let current = b.open[b.open.len() - 1];
        if !rest.starts_with('<') {
            let end = rest.find('<').map_or(xml.len(), |n| at + n);
            let text = b.dom.add("".into(), unescape(&xml[at..end], false), (0, 0));
            b.dom.insert(text, current, NONE);
            at = end;
        } else if rest.starts_with("<!--") {
            at = skip("-->");
        } else if rest.starts_with("<![CDATA[") {
            let end = skip("]]>");
            let inner = xml[at + 9..end].trim_end_matches("]]>");
            let text = b.dom.add("".into(), inner.into(), (0, 0));
            b.dom.insert(text, current, NONE);
            at = end;
        } else if rest.starts_with("<?") {
            at = skip("?>");
        } else if rest.starts_with("<!") {
            let list = rest.find(['[', '>']).is_some_and(|n| rest[n..].starts_with('['));
            at = if list { skip("]>") } else { skip(">") };
        } else if let Some(name) = rest.strip_prefix("</") {
            let name = name.split(['>', ' ', '\t', '\r', '\n']).next().unwrap_or("");
            let name = &name[local(name)..];
            complete &= current != 0 && b.dom.name(current) == name && rest.contains('>');
            let open = b.open.iter().rposition(|&i| b.dom.name(i) == name);
            b.open.truncate(open.unwrap_or(b.open.len()).max(1));
            at = skip(">");
        } else {
            let starts = |c: &u8| c.is_ascii_alphabetic() || *c == b'_' || *c >= 128;
            if !bytes.get(at + 1).is_some_and(starts) {
                at += 1;
                continue;
            }
            let from = at + 1;
            let first = b.dom.attrs.len();
            let Some((name, attrs, closed, after)) = b.tag(xml, from) else {
                complete = false;
                break;
            };
            // The tag as written: XML tells capitals apart.
            let written = &xml[from..from + name.len()];
            for a in b.dom.attrs[first..].iter_mut().filter(|_| !whole) {
                if let Some(short) = a.0.find(':').map(|n| a.0[n + 1..].to_string()) {
                    a.0 = short.into();
                }
            }
            let i = b.dom.add(written[local(written)..].into(), "".into(), attrs);
            b.dom.insert(i, current, NONE);
            if !closed && b.open.len() < DEEPEST {
                b.open.push(i);
            }
            at = after;
        }
    }
    (b.dom, complete && b.open.len() == 1)
}

impl<'a> Builder<'a> {
    /// An empty document; `size` is that of the text to come.
    fn new(size: usize) -> Self {
        let dom = Dom { nodes: Vec::with_capacity(size / 32 + 8), attrs: vec![] };
        let mut b = Builder {
            dom,
            open: vec![0],
            formatting: vec![],
            head: NONE,
            body: NONE,
            form: NONE,
            tables: 0,
            quirks: true,
            foster: false,
        };
        b.dom.add("#root".into(), "".into(), (0, 0));
        b
    }

    fn run(&mut self, html: &'a str) {
        let bytes = html.as_bytes();
        let mut at = 0;
        let mut skip_newline = false;
        while at < html.len() && self.dom.nodes.len() < MOST {
            let next = html[at..].find('<').map_or(html.len(), |n| at + n);
            // A "<" that starts no tag is text.
            let mut end = next;
            while end < html.len()
                && !matches!(bytes.get(end + 1), Some(b'/' | b'!' | b'?' | b'a'..=b'z' | b'A'..=b'Z'))
            {
                end = html[end + 1..].find('<').map_or(html.len(), |n| end + 1 + n);
            }
            if end > at {
                let mut text = &html[at..end];
                if std::mem::take(&mut skip_newline) {
                    text = text.strip_prefix("\r").unwrap_or(text);
                    text = text.strip_prefix("\n").unwrap_or(text);
                }
                self.text(unescape(text, false));
                at = end;
                continue;
            }
            skip_newline = false;
            let rest = &html[at..];
            if let Some(body) = rest.strip_prefix("<!--") {
                let used = if body.starts_with('>') {
                    1
                } else if body.starts_with("->") {
                    2
                } else {
                    let plain = body.find("-->").map_or(body.len(), |n| n + 3);
                    let bang = body[..plain].find("--!>").map_or(plain, |n| n + 4);
                    plain.min(bang)
                };
                at += 4 + used;
                continue;
            }
            if rest.starts_with("<![CDATA[") && self.in_foreign() {
                let end = rest.find("]]>").unwrap_or(rest.len());
                self.text(rest[9..end].into());
                at += (end + 3).min(rest.len());
                continue;
            }
            let close = bytes.get(at + 1) == Some(&b'/');
            let from = at + 1 + close as usize;
            if !bytes.get(from).is_some_and(u8::is_ascii_alphabetic) {
                let doctype = rest.as_bytes().get(..9);
                if doctype.is_some_and(|d| d.eq_ignore_ascii_case(b"<!doctype")) {
                    self.quirks = false;
                }
                if rest == "</" {
                    self.text(rest.into());
                }
                at = html[at..].find('>').map_or(html.len(), |n| at + n + 1);
                continue;
            }
            let Some((name, attrs, closed, after)) = self.tag(html, from) else {
                return; // The text ends inside a tag.
            };
            at = after;
            if close {
                self.end(&name);
                continue;
            }
            let raw = is_raw(&name) && !self.in_foreign();
            skip_newline = matches!(&*name, "pre" | "listing" | "textarea");
            let decode = matches!(&*name, "title" | "textarea");
            let kind = name.clone();
            self.start(name, attrs, closed);
            if raw {
                let end = raw_end(&html[at..], &kind).map_or(html.len(), |n| at + n);
                if end > at && self.current_is(&kind) {
                    let text = &html[at..end];
                    let text = if decode { unescape(text, false) } else { text.into() };
                    self.append_text(text);
                }
                if self.current_is(&kind) {
                    self.pop();
                }
                let done = html[end..].find('>').map_or(html.len(), |n| end + n + 1);
                at = done;
            }
        }
    }

    /// Name, attributes, whether it ends in "/>", and where the text goes on.
    #[allow(clippy::type_complexity)]
    fn tag(&mut self, html: &'a str, from: usize) -> Option<(Text<'a>, (u32, u32), bool, usize)> {
        let b = html.as_bytes();
        let stop = |mut i: usize, set: &[u8]| {
            while i < b.len() && !b[i].is_ascii_whitespace() && !set.contains(&b[i]) {
                i += 1;
            }
            i
        };
        let end = stop(from, b"/>");
        let name = lower(&html[from..end]);
        let first = self.dom.attrs.len() as u32;
        let (mut i, mut closed) = (end, false);
        loop {
            while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
                closed = b[i] == b'/';
                i += 1;
            }
            if i >= b.len() || self.dom.attrs.len() >= MOST {
                return None;
            }
            if b[i] == b'>' {
                let attrs = (first, self.dom.attrs.len() as u32);
                return Some((name, attrs, closed, i + 1));
            }
            closed = false;
            let end = stop(i + 1, b"/>=");
            let key = lower(&html[i..end]);
            i = end;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            let mut value = "";
            if b.get(i) == Some(&b'=') {
                i += 1;
                while i < b.len() && b[i].is_ascii_whitespace() {
                    i += 1;
                }
                match b.get(i) {
                    Some(q @ (b'"' | b'\'')) => {
                        let end = i + 1 + html[i + 1..].find(*q as char)?;
                        value = &html[i + 1..end];
                        i = end + 1;
                    }
                    _ => {
                        let end = stop(i, b">");
                        value = &html[i..end];
                        i = end;
                    }
                }
            }
            self.dom.attrs.push((key, unescape(value, true)));
        }
    }

    fn current(&self) -> u32 {
        *self.open.last().unwrap_or(&1)
    }

    fn current_is(&self, name: &str) -> bool {
        self.dom.name(self.current()) == name
    }

    fn in_foreign(&self) -> bool {
        let n = self.dom.node(self.current());
        n.foreign && !matches!(&*n.name, "foreignobject" | "desc" | "title" | "annotation-xml")
    }

    fn pop(&mut self) -> u32 {
        let i = self.open.pop().unwrap_or(1);
        self.tables -= (self.dom.name(i) == "table") as usize;
        if self.open.is_empty() {
            self.open.push(1);
        }
        i
    }

    fn pop_until(&mut self, name: &str) {
        while self.open.len() > 1 {
            let i = self.pop();
            if self.dom.name(i) == name {
                break;
            }
        }
    }

    fn pop_through(&mut self, id: u32) {
        while self.open.len() > 1 && self.pop() != id {}
    }

    /// Whether `test` holds for an open element not hidden behind a border.
    fn scope(&self, borders: &[&str], test: impl Fn(&str) -> bool) -> bool {
        for &i in self.open.iter().rev() {
            let n = self.dom.node(i);
            if !n.foreign && test(&n.name) {
                return true;
            }
            let border = matches!(
                &*n.name,
                "applet"
                    | "caption"
                    | "html"
                    | "table"
                    | "td"
                    | "th"
                    | "marquee"
                    | "object"
                    | "template"
                    | "foreignobject"
            );
            if border || borders.contains(&&*n.name) {
                return false;
            }
        }
        false
    }

    fn in_scope(&self, name: &str) -> bool {
        self.scope(&[], |n| n == name)
    }

    fn in_table_scope(&self, name: &str) -> bool {
        self.open
            .iter()
            .rev()
            .map(|&i| self.dom.name(i))
            .take_while(|n| *n == name || *n != "table" && *n != "html")
            .any(|n| n == name)
    }

    fn close_implied(&mut self, except: &str) {
        while matches!(
            self.dom.name(self.current()),
            "dd" | "dt" | "li" | "optgroup" | "option" | "p" | "rb" | "rp" | "rt" | "rtc"
        ) && !self.current_is(except)
        {
            self.pop();
        }
    }

    fn close_p(&mut self) {
        if self.scope(&["button"], |n| n == "p") {
            self.close_implied("p");
            self.pop_until("p");
        }
    }

    /// Opens the head, again if it was closed before the body began.
    fn need_head(&mut self, attrs: (u32, u32)) {
        if self.head == NONE {
            self.head = self.dom.add("head".into(), "".into(), attrs);
            self.dom.insert(self.head, 1, NONE);
        }
        if self.open.len() == 1 {
            self.open.push(self.head);
        }
    }

    fn need_body(&mut self) {
        if self.body == NONE {
            self.open.truncate(1);
            self.body = self.dom.add("body".into(), "".into(), (0, 0));
            self.dom.insert(self.body, 1, NONE);
            self.open.push(self.body);
        }
    }

    /// Where a new node goes: into the current element, or in front of the
    /// table when the table cannot hold it.
    fn place(&self) -> (u32, u32) {
        let current = self.current();
        if self.foster && TABLE_PARTS.contains(&self.dom.name(current)) {
            let table = self.open.iter().rposition(|&i| self.dom.name(i) == "table");
            if let Some(at) = table {
                let table = self.open[at];
                return match self.dom.node(table).parent {
                    NONE => (self.open[at - 1], NONE),
                    parent => (parent, table),
                };
            }
        }
        (current, NONE)
    }

    fn add(&mut self, name: Text<'a>, attrs: (u32, u32)) -> u32 {
        let i = self.dom.add(name, "".into(), attrs);
        let (parent, before) = self.place();
        self.dom.insert(i, parent, before);
        i
    }

    fn push(&mut self, name: Text<'a>, attrs: (u32, u32)) -> u32 {
        // Deeper than browsers go: what follows stands side by side.
        if self.open.len() >= DEEPEST {
            self.pop();
        }
        self.tables += (name == "table") as usize;
        let i = self.add(name, attrs);
        self.open.push(i);
        i
    }

    fn append_text(&mut self, text: Text<'a>) {
        let i = self.dom.add("".into(), text, (0, 0));
        let (parent, before) = self.place();
        self.dom.insert(i, parent, before);
    }

    fn text(&mut self, text: Text<'a>) {
        let blank = text.bytes().all(|b| b.is_ascii_whitespace());
        if self.body == NONE && blank {
            return;
        }
        self.need_body();
        if self.in_foreign() {
            return self.append_text(text);
        }
        let in_table = self.tables > 0 && TABLE_PARTS.contains(&self.dom.name(self.current()));
        if in_table && blank {
            return self.append_text(text);
        }
        self.foster = in_table;
        self.reconstruct();
        self.append_text(text);
        self.foster = false;
    }

    /// Formatting left open by a closed block goes on in the next one.
    fn reconstruct(&mut self) {
        let mut from = self.formatting.len();
        while from > 0
            && let Some(i) = self.formatting[from - 1]
            && !self.open.contains(&i)
        {
            from -= 1;
        }
        for at in from..self.formatting.len() {
            if let Some(i) = self.formatting[at] {
                let (name, attrs) = (self.dom.node(i).name.clone(), self.dom.node(i).attrs);
                self.formatting[at] = Some(self.push(name, attrs));
            }
        }
    }

    fn push_formatting(&mut self, i: u32) {
        // At most three alike are kept open.
        let alike = |b: &Self, j: u32| b.dom.name(i) == b.dom.name(j) && b.dom.attrs(i) == b.dom.attrs(j);
        let mut same = vec![];
        for (at, entry) in self.formatting.iter().enumerate().rev() {
            match entry {
                None => break,
                Some(j) if alike(self, *j) => same.push(at),
                Some(_) => {}
            }
        }
        let since = self.formatting.iter().rev().take_while(|e| e.is_some()).count();
        if same.len() >= 3 {
            self.formatting.remove(same[same.len() - 1]);
        } else if since >= 32 {
            // Each would be opened again in every later paragraph.
            self.formatting.remove(self.formatting.len() - since);
        }
        self.formatting.push(Some(i));
    }

    fn clear_formatting(&mut self) {
        while let Some(Some(_)) = self.formatting.pop() {}
    }

    /// Closes table parts until one of `names` is current.
    fn back_to(&mut self, names: &[&str]) {
        while self.open.len() > 1 && !names.contains(&self.dom.name(self.current())) {
            self.pop();
        }
    }

    fn close_cell(&mut self) {
        self.close_implied("");
        while self.open.len() > 1 {
            let i = self.pop();
            if matches!(self.dom.name(i), "td" | "th" | "caption") {
                break;
            }
        }
        self.clear_formatting();
    }

    /// The table part the parser is in: "cell" stands for a caption too, and
    /// "" for ordinary content.
    fn table_part(&self) -> &'static str {
        if self.tables == 0 {
            return "";
        }
        for &i in self.open.iter().rev() {
            match self.dom.name(i) {
                "td" | "th" | "caption" => return "cell",
                "tr" => return "tr",
                "tbody" | "thead" | "tfoot" => return "tbody",
                "colgroup" => return "colgroup",
                "table" => return "table",
                "template" => return "",
                _ => {}
            }
        }
        ""
    }

    fn start(&mut self, name: Text<'a>, attrs: (u32, u32), closed: bool) {
        if self.in_foreign() {
            let font = &*name == "font"
                && self.dom.attrs[attrs.0 as usize..attrs.1 as usize]
                    .iter()
                    .any(|a| matches!(&*a.0, "color" | "face" | "size"));
            if !breaks_out(&name) && !font {
                let i = self.push(name, attrs);
                self.dom.nodes[i as usize].foreign = true;
                if closed {
                    self.pop();
                }
                return;
            }
            while self.in_foreign() && self.open.len() > 1 {
                self.pop();
            }
        }
        match &*name {
            "html" => {
                if self.dom.node(1).attrs.0 == self.dom.node(1).attrs.1 {
                    self.dom.nodes[1].attrs = attrs;
                }
                return;
            }
            "head" if self.body == NONE => return self.need_head(attrs),
            "head" | "frameset" | "frame" => return,
            "body" => {
                self.need_body();
                let body = &mut self.dom.nodes[self.body as usize];
                if body.attrs.0 == body.attrs.1 {
                    body.attrs = attrs;
                }
                return;
            }
            "base" | "basefont" | "bgsound" | "link" | "meta" | "title" | "noframes" | "script" | "style"
            | "template" | "noscript"
                if self.body == NONE =>
            {
                let void = is_void(&name);
                self.need_head((0, 0));
                self.push(name, attrs);
                if void {
                    self.pop();
                }
                return;
            }
            _ => self.need_body(),
        }
        let part = self.table_part();
        if !part.is_empty() {
            match (&*name, part) {
                (
                    "caption" | "col" | "colgroup" | "tbody" | "td" | "tfoot" | "th" | "thead" | "tr",
                    "cell",
                ) => {
                    self.close_cell();
                    return self.start(name, attrs, closed);
                }
                ("td" | "th", "tr") => {
                    self.back_to(&["tr"]);
                    self.push(name, attrs);
                    return self.formatting.push(None);
                }
                ("td" | "th", _) => {
                    self.start("tr".into(), (0, 0), false);
                    return self.start(name, attrs, closed);
                }
                ("tr", "tbody") => {
                    self.back_to(&["tbody", "tfoot", "thead"]);
                    self.push(name, attrs);
                    return;
                }
                ("tr", "tr") => {
                    self.back_to(&["tr"]);
                    self.pop();
                    return self.start(name, attrs, closed);
                }
                ("tr", _) => {
                    self.start("tbody".into(), (0, 0), false);
                    return self.start(name, attrs, closed);
                }
                ("caption" | "colgroup" | "tbody" | "tfoot" | "thead", _) => {
                    self.back_to(&["table"]);
                    let caption = name == "caption";
                    self.push(name, attrs);
                    if caption {
                        self.formatting.push(None);
                    }
                    return;
                }
                ("col", "colgroup") => {
                    self.add(name, attrs);
                    return;
                }
                ("col", _) => {
                    self.start("colgroup".into(), (0, 0), false);
                    return self.start(name, attrs, closed);
                }
                ("table", "tr" | "tbody" | "table" | "colgroup") => {
                    self.pop_until("table");
                    return self.start(name, attrs, closed);
                }
                ("script" | "style" | "template", _) => {
                    self.push(name, attrs);
                    return;
                }
                (_, "cell") => {}
                _ => {
                    if part == "colgroup" {
                        self.back_to(&["table"]);
                    }
                    self.foster = true;
                    self.start_in_body(name, attrs, closed);
                    self.foster = false;
                    return;
                }
            }
        }
        self.start_in_body(name, attrs, closed);
    }

    fn start_in_body(&mut self, name: Text<'a>, attrs: (u32, u32), closed: bool) {
        match &*name {
            "caption" | "col" | "colgroup" | "tbody" | "td" | "tfoot" | "th" | "thead" | "tr" => {}
            n if is_block(n) || matches!(n, "p" | "pre" | "listing") => {
                self.close_p();
                self.push(name, attrs);
            }
            n if is_heading(n) => {
                self.close_p();
                if is_heading(self.dom.name(self.current())) {
                    self.pop();
                }
                self.push(name, attrs);
            }
            "form" => {
                if self.form == NONE {
                    self.close_p();
                    self.form = self.push(name, attrs);
                }
            }
            "li" | "dd" | "dt" => {
                let same = |n: &str| n == name || name != "li" && matches!(n, "dd" | "dt");
                for at in (0..self.open.len()).rev() {
                    let n = self.dom.name(self.open[at]);
                    if same(n) {
                        let n = n.to_string();
                        self.close_implied(&n);
                        self.pop_until(&n);
                        break;
                    }
                    if is_special(n) && !matches!(n, "address" | "div" | "p") {
                        break;
                    }
                }
                self.close_p();
                self.push(name, attrs);
            }
            "button" => {
                if self.in_scope("button") {
                    self.close_implied("");
                    self.pop_until("button");
                }
                self.reconstruct();
                self.push(name, attrs);
            }
            n if is_formatting(n) => {
                if n == "a" {
                    let last = self.formatting.iter().rev().map_while(|e| *e);
                    if let Some(i) = last.into_iter().find(|&i| self.dom.name(i) == "a") {
                        self.adopt("a");
                        self.formatting.retain(|e| *e != Some(i));
                        self.open.retain(|e| *e != i);
                    }
                } else if n == "nobr" && self.in_scope("nobr") {
                    self.adopt("nobr");
                }
                self.reconstruct();
                let i = self.push(name, attrs);
                self.push_formatting(i);
            }
            "applet" | "marquee" | "object" => {
                self.reconstruct();
                self.push(name, attrs);
                self.formatting.push(None);
            }
            "table" => {
                if !self.quirks {
                    self.close_p();
                }
                self.push(name, attrs);
            }
            "hr" => {
                self.close_p();
                self.add(name, attrs);
            }
            "image" => {
                self.reconstruct();
                self.add("img".into(), attrs);
            }
            n if is_void(n) => {
                if !matches!(n, "param" | "source" | "track" | "link" | "meta" | "base") {
                    self.reconstruct();
                }
                self.add(name, attrs);
            }
            "xmp" => {
                self.close_p();
                self.reconstruct();
                self.push(name, attrs);
            }
            n if is_raw(n) => {
                self.push(name, attrs);
            }
            "option" | "optgroup" => {
                if self.current_is("option") {
                    self.pop();
                }
                self.reconstruct();
                self.push(name, attrs);
            }
            "rb" | "rtc" | "rp" | "rt" => {
                if self.in_scope("ruby") {
                    self.close_implied(if matches!(&*name, "rp" | "rt") { "rtc" } else { "" });
                }
                self.push(name, attrs);
            }
            "svg" | "math" => {
                self.reconstruct();
                let i = self.push(name, attrs);
                self.dom.nodes[i as usize].foreign = true;
                if closed {
                    self.pop();
                }
            }
            _ => {
                self.reconstruct();
                self.push(name, attrs);
            }
        }
    }

    fn end(&mut self, name: &str) {
        if matches!(name, "br" | "p") {
            while self.in_foreign() && self.open.len() > 1 {
                self.pop();
            }
        } else if self.dom.node(self.current()).foreign {
            // The nearest open element of that name, inside the drawing.
            for at in (0..self.open.len()).rev() {
                let n = self.dom.node(self.open[at]);
                if !n.foreign {
                    break;
                }
                if n.name == name {
                    let id = self.open[at];
                    return self.pop_through(id);
                }
            }
        }
        if self.body == NONE && !matches!(name, "body" | "html" | "br") {
            if self.current_is(name) {
                self.pop();
            }
            return;
        }
        self.need_body();
        let part = self.table_part();
        if !part.is_empty() {
            match name {
                "table" => {
                    if self.in_table_scope("table") {
                        if part == "cell" {
                            self.close_cell();
                        }
                        self.pop_until("table");
                    }
                    return;
                }
                "td" | "th" | "caption" => {
                    if self.in_table_scope(name) {
                        self.close_implied("");
                        self.pop_until(name);
                        self.clear_formatting();
                    }
                    return;
                }
                "tr" | "tbody" | "tfoot" | "thead" | "colgroup" => {
                    if self.in_table_scope(name) {
                        if part == "cell" {
                            self.close_cell();
                        }
                        self.pop_until(name);
                    }
                    return;
                }
                "col" => return,
                _ => {}
            }
            self.foster = part != "cell";
        }
        self.end_in_body(name);
        self.foster = false;
    }

    fn end_in_body(&mut self, name: &str) {
        match name {
            "body" | "html" | "head" | "caption" | "col" | "colgroup" | "tbody" | "td" | "tfoot" | "th"
            | "thead" | "tr" => {}
            "p" => {
                if !self.scope(&["button"], |n| n == "p") {
                    self.push("p".into(), (0, 0));
                }
                self.close_p();
            }
            "br" => self.start_in_body("br".into(), (0, 0), false),
            "li" => {
                if self.scope(&["ol", "ul"], |n| n == "li") {
                    self.close_implied("li");
                    self.pop_until("li");
                }
            }
            "form" => {
                let form = std::mem::replace(&mut self.form, NONE);
                if form != NONE && self.open.contains(&form) && self.in_scope("form") {
                    self.close_implied("");
                    self.open.retain(|i| *i != form);
                }
            }
            n if is_heading(n) => {
                if self.scope(&[], is_heading) {
                    self.close_implied("");
                    while self.open.len() > 1 {
                        let i = self.pop();
                        if is_heading(self.dom.name(i)) {
                            break;
                        }
                    }
                }
            }
            n if is_formatting(n) => self.adopt(n),
            "applet" | "marquee" | "object" => {
                if self.in_scope(name) {
                    self.close_implied("");
                    self.pop_until(name);
                    self.clear_formatting();
                }
            }
            n if is_block(n) || matches!(n, "pre" | "listing" | "button" | "dd" | "dt") => {
                if self.in_scope(n) {
                    self.close_implied(if matches!(n, "dd" | "dt") { n } else { "" });
                    self.pop_until(n);
                }
            }
            _ => self.end_other(name),
        }
    }

    fn end_other(&mut self, name: &str) {
        for at in (0..self.open.len()).rev() {
            let id = self.open[at];
            if self.dom.name(id) == name {
                self.close_implied(name);
                if self.open.contains(&id) {
                    self.pop_through(id);
                }
                return;
            }
            if is_special(self.dom.name(id)) {
                return;
            }
        }
    }

    /// The standard's "adoption agency": sorts out formatting that ends
    /// inside a block it does not enclose, as in <b>one<p>two</b>three</p>.
    fn adopt(&mut self, name: &str) {
        let current = self.current();
        if self.dom.name(current) == name && !self.formatting.contains(&Some(current)) {
            self.pop();
            return;
        }
        for _ in 0..8 {
            let entry = (0..self.formatting.len())
                .rev()
                .take_while(|&at| self.formatting[at].is_some())
                .find(|&at| self.formatting[at].is_some_and(|i| self.dom.name(i) == name));
            let Some(entry) = entry else {
                return self.end_other(name);
            };
            let element = self.formatting[entry].unwrap_or(1);
            let Some(at) = self.open.iter().position(|i| *i == element) else {
                self.formatting.remove(entry);
                return;
            };
            if !self.in_scope(name) {
                return;
            }
            let block = (at + 1..self.open.len()).find(|&i| is_special(self.dom.name(self.open[i])));
            let Some(block_at) = block else {
                self.pop_through(element);
                self.formatting.remove(entry);
                return;
            };
            let (block, ancestor) = (self.open[block_at], self.open[at - 1]);
            let mut bookmark = entry;
            let (mut last, mut position) = (block, block_at);
            let mut count = 0;
            loop {
                position -= 1;
                let node = self.open[position];
                if node == element {
                    break;
                }
                count += 1;
                let mut kept = self.formatting.iter().position(|e| *e == Some(node));
                if count > 3
                    && let Some(k) = kept.take()
                {
                    self.formatting.remove(k);
                    bookmark -= (k < bookmark) as usize;
                }
                let Some(kept) = kept else {
                    self.open.remove(position);
                    continue;
                };
                let (name, attrs) = (self.dom.node(node).name.clone(), self.dom.node(node).attrs);
                let copy = self.dom.add(name, "".into(), attrs);
                self.formatting[kept] = Some(copy);
                self.open[position] = copy;
                if last == block {
                    bookmark = kept + 1;
                }
                self.dom.insert(last, copy, NONE);
                last = copy;
            }
            let parent = if TABLE_PARTS.contains(&self.dom.name(ancestor)) {
                let table = self.open.iter().rposition(|&i| self.dom.name(i) == "table");
                table.map(|t| self.open[t])
            } else {
                None
            };
            match parent.map(|t| (self.dom.node(t).parent, t)) {
                Some((parent, table)) if parent != NONE => self.dom.insert(last, parent, table),
                _ => self.dom.insert(last, ancestor, NONE),
            }
            let node = self.dom.node(element);
            let (name, attrs) = (node.name.clone(), node.attrs);
            let copy = self.dom.add(name, "".into(), attrs);
            while self.dom.node(block).first != NONE {
                let child = self.dom.node(block).first;
                self.dom.insert(child, copy, NONE);
            }
            self.dom.insert(copy, block, NONE);
            if let Some(old) = self.formatting.iter().position(|e| *e == Some(element)) {
                self.formatting.remove(old);
                bookmark -= (old < bookmark) as usize;
            }
            self.formatting.insert(bookmark.min(self.formatting.len()), Some(copy));
            self.open.retain(|i| *i != element);
            let after = self.open.iter().position(|i| *i == block).unwrap_or(0) + 1;
            self.open.insert(after, copy);
        }
    }
}

/// Where the end tag of a text-only element starts.
fn raw_end(html: &str, name: &str) -> Option<usize> {
    let b = html.as_bytes();
    let mut from = 0;
    while let Some(at) = html[from..].find("</").map(|n| from + n) {
        let end = at + 2 + name.len();
        if b.get(at + 2..end).is_some_and(|n| n.eq_ignore_ascii_case(name.as_bytes()))
            && b.get(end).is_none_or(|c| c.is_ascii_whitespace() || matches!(c, b'/' | b'>'))
        {
            return Some(at);
        }
        from = at + 2;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_an_end() {
        // Neither of them may take long or much memory.
        for page in ["<!>".repeat(1 << 20), "<b>".repeat(MOST + 9), format!("<a{}>", " b".repeat(MOST + 9))] {
            assert!(parse(&page).nodes.len() < MOST + 600);
            assert!(parse_xml(&page).nodes.len() <= MOST);
        }
    }
}
