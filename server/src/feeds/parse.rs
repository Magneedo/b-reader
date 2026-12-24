//! Reads feeds: RSS 0.9 to 2.0, RDF and Atom, as they are really written. What
//! comes out is ready to store, and always the same for the same feed: that is
//! how articles are recognised.

use std::borrow::Cow;

use super::conf::Val;
use super::escape;
use super::pure::{self, pure, safe, trim, whole};
use crate::dom::{self, Dom, NONE};
use crate::time::{self, Zone};
use crate::{add, util};

/// A feed. Names and addresses are escaped and texts clean, as in the database.
#[derive(Default)]
pub struct Found {
    pub title: String,
    pub site: String,
    pub about: String,
    pub icon: String,
    /// Where the feed says it is.
    pub own: String,
    pub items: Vec<Item>,
}

#[derive(Clone, Default)]
pub struct Item {
    pub id: String,
    pub link: String,
    pub title: String,
    /// The title with its markup still visible: some ids are made from it.
    pub named: String,
    pub content: String,
    pub author: String,
    pub tags: String,
    /// 0 when nobody said.
    pub date: i64,
    pub attrs: Val,
}

/// Most of everything that one article may have.
const MANY: usize = 300;

#[derive(Clone, Copy, PartialEq)]
enum Space {
    Rss,
    Atom,
    /// Atom before it was a standard.
    Old,
    Rdf,
    Content,
    Dublin,
    Media,
    Itunes,
    Other,
}

impl Space {
    fn of(address: &str) -> Space {
        let address = address.trim().to_ascii_lowercase();
        let name = address.split_once("://").map_or(&*address, |a| a.1).trim_end_matches(['/', '#']);
        match name {
            "www.w3.org/2005/atom" => Space::Atom,
            "purl.org/atom/ns" => Space::Old,
            "purl.org/rss/1.0" | "my.netscape.com/rdf/simple/0.9" => Space::Rss,
            "www.w3.org/1999/02/22-rdf-syntax-ns" => Space::Rdf,
            "purl.org/rss/1.0/modules/content" => Space::Content,
            "purl.org/dc/elements/1.1" | "purl.org/dc/elements/1.0" => Space::Dublin,
            "search.yahoo.com/mrss" | "video.search.yahoo.com/mrss" | "www.rssboard.org/media-rss" => {
                Space::Media
            }
            "www.itunes.com/dtds/podcast-1.0.dtd" => Space::Itunes,
            _ => Space::Other,
        }
    }

    /// What a prefix means that nobody explained.
    fn usual(prefix: &str) -> Space {
        match prefix {
            "" => Space::Rss,
            "atom" => Space::Atom,
            "rdf" => Space::Rdf,
            "content" => Space::Content,
            "dc" => Space::Dublin,
            "media" => Space::Media,
            "itunes" => Space::Itunes,
            _ => Space::Other,
        }
    }
}

struct Tree<'a> {
    dom: Dom<'a>,
    spaces: Vec<Space>,
    /// Whether elements name bases of their own.
    bases: bool,
    from: &'a str,
    zone: &'a Zone,
}

/// What pictures and sound take over from the article or feed around them.
#[derive(Clone, Default)]
struct Given {
    title: String,
    about: String,
    credit: Option<Vec<String>>,
    thumbs: Vec<String>,
}

/// Reads a feed that came from the address `from`; None when it is none.
/// Times that name no zone are meant in `zone`.
pub fn feed(xml: &str, from: &str, zone: &Zone) -> Option<Found> {
    let xml = visible(xml);
    let tree = Tree::new(&xml, from, zone);
    let named = |i: u32, names: &[&str]| names.contains(&tree.name(i));
    let root = tree.dom.children(0).find(|i| !tree.name(*i).is_empty())?;
    let top = match tree.spaces[root as usize] {
        Space::Atom | Space::Old if named(root, &["feed"]) => root,
        Space::Rss | Space::Rdf | Space::Other if named(root, &["rss", "RDF"]) => {
            tree.dom.children(root).find(|i| named(*i, &["channel"])).unwrap_or(root)
        }
        _ => return None,
    };
    let rdf = named(root, &["RDF"]);
    let first = |rel: &str| tree.links(top, rel, from).into_iter().next().unwrap_or_default();
    let (site, own) = (first("alternate"), first("self"));
    let base = [&site, &own].into_iter().find(|b| !b.is_empty()).map_or(from.into(), |b| super::plain(b));
    let given = tree.given(top, &Given::default(), &base);
    let writers = tree.authors(top);
    let mut found = Found {
        title: tree.title(top, &base).0,
        about: tree.about(top, &base, rdf),
        icon: tree.icon(top, &base),
        site,
        own,
        items: vec![],
    };
    for list in if top == root { vec![root] } else { vec![top, root] } {
        for i in tree.dom.children(list).filter(|i| named(*i, &["item", "entry"])) {
            if !matches!(tree.spaces[i as usize], Space::Other) {
                found.items.push(tree.item(i, &base, rdf, &given, &writers));
            }
        }
    }
    // The end of the feed is missing, and with it half of an article.
    let ends = xml.rmatch_indices('<').map(|(at, _)| &xml[at + 1..]).find_map(|tag| {
        let name = tag.split(|c: char| c.is_whitespace() || c == '>').next().unwrap_or("");
        let bare = name.trim_start_matches('/').rsplit(':').next().unwrap_or("");
        matches!(bare, "item" | "entry").then(|| name.starts_with('/') || name.ends_with('/'))
    });
    if ends == Some(false) {
        found.items.pop();
    }
    Some(found)
}

impl<'a> Tree<'a> {
    fn new(xml: &'a str, from: &'a str, zone: &'a Zone) -> Tree<'a> {
        let dom = dom::parse_mixed(xml);
        // What was explained: prefix, meaning, and the explanation before it.
        let mut told: Vec<(&str, Space, usize)> = vec![("", Space::Rss, 0)];
        let mut scope = vec![0; dom.nodes.len()];
        let mut spaces = vec![Space::Other; dom.nodes.len()];
        for (i, node) in dom.nodes.iter().enumerate().skip(1) {
            scope[i] = scope[node.parent as usize];
            if node.name.is_empty() {
                continue;
            }
            for (key, value) in dom.attrs(i as u32) {
                // Nobody needs hundreds; many could make this slow.
                if let Some(prefix) = key.strip_prefix("xmlns").filter(|_| told.len() < 200) {
                    let space = match Space::of(value) {
                        Space::Other if prefix.is_empty() => Space::Rss,
                        space => space,
                    };
                    told.push((prefix.strip_prefix(':').unwrap_or(""), space, scope[i]));
                    scope[i] = told.len() - 1;
                }
            }
            let prefix = node.name.split_once(':').map_or("", |n| n.0);
            let mut at = scope[i];
            while at > 0 && !told[at].0.eq_ignore_ascii_case(prefix) {
                at = told[at].2;
            }
            spaces[i] = if at > 0 { told[at].1 } else { Space::usual(prefix) };
        }
        Tree { dom, spaces, bases: xml.contains("xml:base"), from, zone }
    }

    /// The name without its prefix; empty for text.
    fn name(&self, i: u32) -> &str {
        let name = self.dom.name(i);
        name.split_once(':').map_or(name, |n| n.1)
    }

    fn kids<'b>(&'b self, i: u32, space: Space, name: &'b str) -> impl Iterator<Item = u32> + 'b {
        self.dom.children(i).filter(move |&k| self.spaces[k as usize] == space && self.name(k) == name)
    }

    fn kid(&self, i: u32, space: Space, name: &str) -> Option<u32> {
        self.kids(i, space, name).next()
    }

    fn attr(&self, i: u32, name: &str) -> &str {
        self.dom.attr(i, name).unwrap_or("")
    }

    /// The text of an element, or the HTML when it holds tags that nobody escaped.
    fn said(&self, i: u32) -> Cow<'_, str> {
        let said = self.raw(i);
        match said.contains(odd) {
            true => said.replace(odd, "").into(),
            false => said,
        }
    }

    fn raw(&self, i: u32) -> Cow<'_, str> {
        let first = self.dom.node(i).first;
        if first == NONE {
            return "".into();
        }
        if self.dom.node(first).next == NONE && self.dom.name(first).is_empty() {
            return (*self.dom.node(first).text).into();
        }
        let mut out = String::new();
        let bare = self.dom.children(i).all(|k| self.dom.name(k).is_empty());
        if bare {
            self.dom.children(i).for_each(|k| out.push_str(&self.dom.node(k).text))
        } else {
            self.inner(i, &mut out)
        }
        out.into()
    }

    /// Writes the tags in an element as HTML.
    fn inner(&self, top: u32, out: &mut String) {
        const SINGLE: &[&str] =
            &["area", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "wbr"];
        let mut open: Vec<u32> = vec![];
        for i in self.dom.descendants(top) {
            while open.last().is_some_and(|&o| self.dom.node(i).parent != o) {
                add!(out, "</{}>", self.name(open.pop().unwrap_or(top)));
            }
            let name = self.name(i);
            if name.is_empty() {
                out.push_str(&pure::text(&self.dom.node(i).text));
                continue;
            }
            add!(out, "<{name}");
            for (key, value) in self.dom.attrs(i).iter().filter(|a| !a.0.contains(':')) {
                add!(out, " {key}=\"{}\"", escape(value));
            }
            out.push('>');
            if !SINGLE.contains(&name) {
                open.push(i);
            }
        }
        open.into_iter().rev().for_each(|o| add!(out, "</{}>", self.name(o)));
    }

    /// A short text without markup, escaped.
    fn word(&self, i: u32) -> String {
        escape(trim(&self.said(i)))
    }

    /// Where the addresses in an element start, if it says so itself.
    fn base(&self, i: u32) -> Option<String> {
        if !self.bases {
            return None;
        }
        let mut all = vec![];
        let mut at = i;
        while at != NONE {
            all.extend(self.dom.attr(at, "xml:base"));
            at = self.dom.node(at).parent;
        }
        let mut base = None;
        for one in all.into_iter().rev() {
            base = whole(one, base.as_deref().unwrap_or(self.from)).or(base);
        }
        base
    }

    /// An address, whole, harmless and escaped.
    fn address(&self, i: u32, raw: &str, base: &str) -> String {
        let own = self.base(i);
        let base = own.as_deref().unwrap_or(base);
        escape(&safe(whole(raw, base).unwrap_or_else(|| trim(raw).to_string())))
    }

    /// Links by what they are for.
    fn links(&self, i: u32, rel: &str, base: &str) -> Vec<String> {
        let mut out = vec![];
        for space in [Space::Atom, Space::Old] {
            for l in self.kids(i, space, "link").take(MANY) {
                let kind = self.dom.attr(l, "rel").unwrap_or("alternate");
                let kind = kind.strip_prefix("http://www.iana.org/assignments/relation/").unwrap_or(kind);
                let to = self.attr(l, "href");
                if kind == rel && !to.is_empty() {
                    out.push(self.address(l, to, base));
                }
            }
        }
        if rel == "alternate" {
            let link =
                self.kids(i, Space::Rss, "link").map(|l| (l, self.said(l))).find(|l| !trim(&l.1).is_empty());
            out.extend(link.map(|(l, to)| self.address(l, &to, base)));
        }
        out
    }

    /// The title without markup, and as ids know it.
    fn title(&self, i: u32, base: &str) -> (String, String) {
        let spaces = [Space::Atom, Space::Old, Space::Rss, Space::Dublin];
        let Some(k) = spaces.iter().find_map(|s| self.kid(i, *s, "title")) else { return Default::default() };
        let kind = self.attr(k, "type");
        match self.spaces[k as usize] {
            // Nobody knows whether these are HTML, so it has to look like it.
            Space::Rss => {
                let text = self.dom.text(k);
                let text = trim(&text);
                (pure::text(trim(&unmarked(text))), entities(&pure::text(text)))
            }
            Space::Atom | Space::Old if kind.contains("html") => {
                let html = pure(&self.said(k), base);
                (pure::text(trim(&bare(&html))), entities(&html))
            }
            _ => (self.word(k), entities(&self.word(k))),
        }
    }

    /// What an element says, as clean HTML.
    fn html(&self, k: u32, base: &str, rdf: bool) -> String {
        let own = self.base(k);
        let base = own.as_deref().unwrap_or(base);
        let said = self.said(k);
        let kind = self.attr(k, "type").to_ascii_lowercase();
        let html = match (self.spaces[k as usize], self.name(k)) {
            (Space::Atom, _) => kind.contains("html") || kind.ends_with("xml"),
            (Space::Old, _) => kind.contains("html") || self.attr(k, "mode") == "xml",
            (Space::Rss, "description") => !rdf || marked(&said),
            (Space::Content, _) | (Space::Itunes, "summary") => true,
            _ => false,
        };
        match html {
            // This wraps XHTML and is no part of it.
            true if kind == "xhtml" => {
                let html = pure(&said, base);
                let inner = html.strip_prefix("<div>").and_then(|h| h.strip_suffix("</div>"));
                inner.map_or(html.clone(), |h| trim(h).to_string())
            }
            true => pure(&said, base),
            // Something else in letters and digits.
            false if kind.contains('/') && !kind.starts_with("text/") => String::new(),
            false => escape(trim(&said)),
        }
    }

    fn content(&self, i: u32, base: &str, rdf: bool) -> String {
        let places = [
            (Space::Atom, "content"),
            (Space::Old, "content"),
            (Space::Content, "encoded"),
            (Space::Atom, "summary"),
            (Space::Old, "summary"),
            (Space::Rss, "description"),
            (Space::Dublin, "description"),
            (Space::Itunes, "summary"),
            (Space::Itunes, "subtitle"),
        ];
        let texts = places.iter().filter_map(|(space, name)| self.kid(i, *space, name));
        texts.map(|k| self.html(k, base, rdf)).find(|t| !matches!(&**t, "" | "0")).unwrap_or_default()
    }

    /// What a feed is about.
    fn about(&self, top: u32, base: &str, rdf: bool) -> String {
        let places = [
            (Space::Atom, "subtitle"),
            (Space::Old, "tagline"),
            (Space::Rss, "description"),
            (Space::Dublin, "description"),
            (Space::Itunes, "summary"),
            (Space::Itunes, "subtitle"),
        ];
        let text = places.iter().find_map(|(space, name)| self.kid(top, *space, name));
        text.map(|k| self.html(k, base, rdf)).unwrap_or_default()
    }

    /// A picture that is small and square enough for a list.
    fn icon(&self, top: u32, base: &str) -> String {
        if let Some(k) = self.kid(top, Space::Atom, "icon") {
            return self.address(k, &self.said(k), base);
        }
        let Some(image) = self.kid(top, Space::Rss, "image") else { return String::new() };
        let part = |name: &str| self.kid(image, Space::Rss, name);
        let size = |name: &str| part(name).map(|k| self.word(k));
        match part("url") {
            Some(k) if size("width").is_some() && size("width") == size("height") => {
                self.address(k, &self.said(k), base)
            }
            _ => String::new(),
        }
    }

    fn authors(&self, i: u32) -> Vec<String> {
        let mut out = vec![];
        let person = |a: u32| {
            let space = self.spaces[a as usize];
            let mut parts = ["name", "email"].iter().filter_map(|n| self.kid(a, space, n));
            parts.find_map(|k| Some(self.word(k)).filter(|w| !w.is_empty()))
        };
        out.extend(self.kids(i, Space::Atom, "author").take(MANY).filter_map(person));
        out.extend(self.kid(i, Space::Old, "author").and_then(person));
        out.extend(self.kid(i, Space::Rss, "author").map(|k| self.word(k)));
        for (space, name) in [(Space::Dublin, "creator"), (Space::Itunes, "author")] {
            out.extend(self.kids(i, space, name).take(MANY).map(|k| self.word(k)));
        }
        unique(out)
    }

    fn tags(&self, i: u32) -> Vec<String> {
        let atom = |k: u32| self.dom.attr(k, "label").or(self.dom.attr(k, "term")).unwrap_or("").to_string();
        let mut all: Vec<String> = self.kids(i, Space::Atom, "category").take(MANY).map(atom).collect();
        for (space, name) in [(Space::Rss, "category"), (Space::Dublin, "subject")] {
            all.extend(self.kids(i, space, name).take(MANY).map(|k| self.said(k).into_owned()));
        }
        unique(all.iter().flat_map(|t| t.split(',')).take(MANY).map(|t| escape(trim(t))).collect())
    }

    fn date(&self, i: u32) -> i64 {
        let places = [
            (Space::Atom, "published"),
            (Space::Rss, "pubDate"),
            (Space::Dublin, "date"),
            (Space::Atom, "updated"),
            (Space::Old, "issued"),
            (Space::Old, "created"),
            (Space::Old, "modified"),
        ];
        let mut all = places.iter().filter_map(|(space, name)| self.kid(i, *space, name));
        all.find_map(|k| moment(&self.said(k), self.zone)).unwrap_or(0)
    }

    fn item(&self, i: u32, base: &str, rdf: bool, given: &Given, writers: &[String]) -> Item {
        let guid = self.kid(i, Space::Rss, "guid");
        let mut link = self.links(i, "alternate", base).into_iter().next().unwrap_or_default();
        if let Some(k) = guid.filter(|_| link.is_empty()) {
            let said = self.said(k);
            let told = self.dom.attr(k, "ispermalink").unwrap_or("true");
            if told.trim().eq_ignore_ascii_case("true") && !trim(&said).is_empty() {
                link = self.address(k, &said, base);
            }
        }
        let attrs = self.media(i, base, given);
        if link.is_empty() {
            link =
                attrs.get("enclosures").items().next().map(|e| e.get("url").str().into()).unwrap_or_default();
        }
        // Addresses in the texts start where the article is.
        let near = if link.is_empty() { base.to_string() } else { super::plain(&link) };
        let (title, named) = self.title(i, &near);
        let content = self.content(i, &near, rdf);
        let ids =
            [(Space::Atom, "id"), (Space::Old, "id"), (Space::Rss, "guid"), (Space::Dublin, "identifier")];
        let id = ids.iter().find_map(|(space, name)| Some(self.word(self.kid(i, *space, name)?)));
        let about = || self.dom.attrs(i).iter().find(|a| a.0.ends_with(":about"));
        let id = id.filter(|id| !id.is_empty()).or_else(|| Some(escape(trim(&about()?.1))));
        let mut authors = self.authors(i);
        if authors.is_empty()
            && let Some(source) = self.kid(i, Space::Atom, "source")
        {
            authors = self.authors(source);
        }
        let authors = if authors.is_empty() { writers } else { &authors };
        Item {
            id: id.unwrap_or_default(),
            link,
            title,
            named,
            content,
            author: author(&authors.join("; ")),
            tags: tags(&self.tags(i)),
            date: self.date(i),
            attrs,
        }
    }

    fn given(&self, i: u32, around: &Given, base: &str) -> Given {
        let word = |name: &str, or: &str| {
            self.kid(i, Space::Media, name).map_or_else(|| or.to_string(), |k| self.word(k))
        };
        let credit: Vec<String> =
            self.kids(i, Space::Media, "credit").take(MANY).map(|k| self.word(k)).collect();
        let thumbs =
            self.kids(i, Space::Media, "thumbnail").take(MANY).filter(|k| !self.attr(*k, "url").is_empty());
        let thumbs: Vec<String> = thumbs.map(|k| self.address(k, self.attr(k, "url"), base)).collect();
        Given {
            title: word("title", &around.title),
            about: word("description", &around.about),
            credit: if credit.is_empty() { around.credit.clone() } else { Some(unique(credit)) },
            thumbs: if thumbs.is_empty() { around.thumbs.clone() } else { unique(thumbs) },
        }
    }

    /// Pictures, sound and films, and the small picture of the article.
    fn media(&self, i: u32, base: &str, around: &Given) -> Val {
        let mut attrs = Val::Map(vec![]);
        let mut small = String::new();
        if let Some(k) = self.kid(i, Space::Media, "thumbnail") {
            small = self.address(k, self.attr(k, "url"), base);
            if !self.attr(k, "url").is_empty() && remote(&small) {
                let mut thumb = Val::Map(vec![]);
                for (key, value) in self.dom.attrs(k).iter().filter(|a| !a.0.contains(':')) {
                    thumb.put(key, if &**key == "url" { &small } else { &**value });
                }
                attrs.put("thumbnail", thumb);
            }
        }
        let given = self.given(i, around, base);
        let mut all: Vec<Val> = vec![];
        let mut add = |k: u32, url: &str, given: &Given, names: [&str; 2]| {
            let url = self.address(k, url, base);
            if !remote(&url) || all.len() >= MANY {
                return;
            }
            let mut one = Val::from([("url", url.into())]);
            let mut put = |key: &str, value: &str| {
                if !value.is_empty() {
                    one.put(key, value);
                }
            };
            put("title", &given.title);
            if let Some(credit) = &given.credit {
                one.put("credit", credit.clone());
            }
            let mut put = |key: &str, value: String| {
                if !value.is_empty() {
                    one.put(key, value);
                }
            };
            let lower = |name: &str| escape(trim(self.attr(k, name))).to_ascii_lowercase();
            put("description", given.about.clone());
            put("type", lower("type"));
            put("medium", lower("medium"));
            for (key, name) in [("length", names[0]), ("height", names[1]), ("width", "width")] {
                if let Some(value) = self.dom.attr(k, name).filter(|v| !v.is_empty() || key == "length") {
                    one.put(key, whole_number(value));
                }
            }
            let thumbs = given.thumbs.iter().filter(|t| remote(t) && **t != small);
            let thumbs: Vec<Val> = thumbs.map(|t| t.as_str().into()).collect();
            if !thumbs.is_empty() {
                one.put("thumbnails", thumbs);
            }
            if !all.contains(&one) {
                all.push(one);
            }
        };
        for group in self.kids(i, Space::Media, "group") {
            let given = self.given(group, &given, base);
            let parts: Vec<u32> = self.kids(group, Space::Media, "content").take(MANY).collect();
            let parts: Vec<u32> = parts.into_iter().filter(|k| !self.attr(*k, "url").is_empty()).collect();
            // They all show the same thing.
            let usual = parts.iter().find(|k| self.attr(**k, "isdefault") == "true").or(parts.first());
            for k in usual {
                add(*k, self.attr(*k, "url"), &self.given(*k, &given, base), ["filesize", "height"]);
            }
        }
        for k in self.kids(i, Space::Media, "content") {
            if !self.attr(k, "url").is_empty() {
                add(k, self.attr(k, "url"), &self.given(k, &given, base), ["filesize", "height"]);
            }
        }
        for space in [Space::Atom, Space::Old] {
            for k in self.kids(i, space, "link") {
                if self.attr(k, "rel") == "enclosure" && !self.attr(k, "href").is_empty() {
                    let title = self.dom.attr(k, "title").map(|t| escape(trim(t)));
                    let title = title.unwrap_or_else(|| given.title.clone());
                    add(k, self.attr(k, "href"), &Given { title, ..given.clone() }, ["length", ""]);
                }
            }
        }
        for k in self.kids(i, Space::Rss, "enclosure") {
            if !self.attr(k, "url").is_empty() {
                add(k, self.attr(k, "url"), &given, ["length", ""]);
            }
        }
        attrs.put("enclosures", all);
        attrs
    }
}

// ------------------------------------------------------------ stored texts

fn remote(url: &str) -> bool {
    let start = |s: &str| url.get(..s.len()).is_some_and(|u| u.eq_ignore_ascii_case(s));
    start("http://") || start("https://")
}

/// Characters that no text may have.
fn odd(c: char) -> bool {
    c.is_control() && !matches!(c, '\t' | '\n' | '\r' | '\u{80}'..) || matches!(c, '\u{fffe}' | '\u{ffff}')
}

fn visible(xml: &str) -> Cow<'_, str> {
    if xml.bytes().any(|b| b < 9) { xml.replace(odd, "").into() } else { xml.into() }
}

/// A title without the HTML that some put into it. Tags that are none, or that
/// the title is about, stay.
fn unmarked(text: &str) -> String {
    const LOOKS: [&str; 19] = [
        "a", "abbr", "b", "big", "br", "cite", "code", "em", "font", "i", "mark", "q", "s", "small", "span",
        "strong", "sub", "sup", "u",
    ];
    if !marked(text) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let name = rest[1..].trim_start_matches('/');
        let name = &name[..name.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(name.len())];
        let end = rest.find('>').filter(|_| LOOKS.contains(&&*name.to_ascii_lowercase()));
        out.push_str(if end.is_some() { "" } else { "<" });
        rest = &rest[end.map_or(1, |n| n + 1)..];
    }
    out.push_str(rest);
    dom::unescape(&out, false).into_owned()
}

/// A date the way people write them: also with months in other languages, and
/// as a mere number of seconds.
fn moment(text: &str, zone: &Zone) -> Option<i64> {
    const MONTHS: [(&str, &str); 12] = [
        ("Jan", "januar januari janvier enero ene gennaio gen janeiro jan tammikuu styczeń stycznia"),
        ("Feb", "februar februari février fevrier fév febrero febbraio fevereiro fev helmikuu luty lutego"),
        ("Mar", "märz maerz mär mrz maart mrt mars marzo março marco maaliskuu marzec marca"),
        ("Apr", "april avril avr abril abr aprile huhtikuu kwiecień kwietnia"),
        ("May", "mai mei mayo maggio mag maio maj toukokuu maja"),
        ("Jun", "juni juin junio giugno giu junho kesäkuu czerwiec czerwca"),
        ("Jul", "juli juillet juil julio luglio lug julho heinäkuu lipiec lipca"),
        ("Aug", "august augustus augusti août aout agosto ago elokuu sierpień sierpnia"),
        ("Sep", "september septembre septiembre settembre set setembro syyskuu wrzesień września sept"),
        ("Oct", "oktober octobre octubre ottobre ott outubro out okt lokakuu październik października"),
        ("Nov", "november novembre noviembre novembro marraskuu listopad listopada"),
        (
            "Dec",
            "dezember december décembre decembre déc dez diciembre dic dicembre dezembro joulukuu grudzień grudnia",
        ),
    ];
    let text = trim(text);
    if text.len() > 100 {
        return None;
    }
    if (9..=13).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit()) {
        return text.get(..text.len().min(10)).and_then(|n| n.parse().ok());
    }
    let day = text.len() == 4 || text.len() <= 10 && text.contains('-');
    let mut words: Vec<String> = text.split_whitespace().map(str::to_string).collect();
    for word in &mut words {
        let bare = word.trim_matches(['.', ',']).to_lowercase();
        if let Some((name, _)) = MONTHS.iter().find(|m| m.1.split(' ').any(|w| w == bare)) {
            *word = format!("{name}{}", if word.ends_with(',') { "," } else { "" });
        }
    }
    let starts = |at: usize| words.get(at).and_then(|w| w.chars().next()).map(char::is_alphabetic);
    if (starts(0), starts(1), starts(2)) == (Some(true), Some(false), Some(true)) {
        // The day of the week.
        words.remove(0);
    }
    // "Wed Oct 02 10:00:00 2002": the year comes last, and the zone is UTC.
    let year = words.iter().position(|w| w.len() == 4 && w.bytes().all(|b| b.is_ascii_digit()));
    let clock = words.iter().position(|w| w.contains(':') && !w.contains('T'));
    let late = matches!((clock, year), (Some(clock), Some(year)) if clock >= 2 && clock < year);
    if let (Some(clock), Some(year), true) = (clock, year, late) {
        let year = words.remove(year);
        words.insert(clock, year);
        words.drain(..clock - 2);
    }
    // "10/2/2002" is the American way, unless it cannot be; "2.10.2002" is not.
    let first = words.first()?;
    let parts: Vec<u32> = first.split(['/', '.']).filter_map(|p| p.parse().ok()).collect();
    if let [a, b, year] = parts[..]
        && year > 1000
    {
        let (month, day) = if a > 12 || first.contains('.') { (b, a) } else { (a, b) };
        words[0] = format!("{year}-{month:02}-{day:02}");
    }
    let text = words.join(" ");
    let at = time::parse(&text)?;
    // What follows the clock names the zone; without one the reader's counts.
    let after = text.split_once(':').map_or("", |t| t.1);
    let mut after = after.trim_start_matches(|c: char| c.is_ascii_digit() || ":., ".contains(c));
    if after.get(..2).is_some_and(|h| h.eq_ignore_ascii_case("am") || h.eq_ignore_ascii_case("pm")) {
        after = after[2..].trim();
    }
    let known = late || day || !after.is_empty() || text.ends_with('Z') || text.contains('+');
    Some(if known { at } else { at - zone.at(at - zone.at(at).0 as i64).0 as i64 })
}

/// The digits at the start, as a number.
fn whole_number(text: &str) -> i64 {
    let text = text.trim();
    let end = text.bytes().skip(1).position(|b| !b.is_ascii_digit()).map_or(text.len(), |n| n + 1);
    text.get(..end).and_then(|n| n.parse().ok()).unwrap_or(0)
}

/// Whether a text looks like HTML: character references or end tags.
fn marked(text: &str) -> bool {
    let after = |mark: &str, fits: fn(u8) -> bool| {
        text.match_indices(mark).any(|(at, _)| text.as_bytes().get(at + mark.len()).is_some_and(|b| fits(*b)))
    };
    after("&", |b| b.is_ascii_alphanumeric() || b == b'#') || after("</", |b| b.is_ascii_alphabetic())
}

/// The text of HTML, with its white space.
pub fn bare(html: &str) -> String {
    let dom = dom::parse(html);
    let mut out = String::new();
    for i in dom.descendants(0) {
        let node = dom.node(i);
        if !matches!(dom.name(if node.parent == NONE { 0 } else { node.parent }), "script" | "style") {
            out.push_str(&node.text);
        }
    }
    out
}

/// Fixed spaces as they were when ids were made.
fn entities(html: &str) -> String {
    html.replace('\u{a0}', "&nbsp;")
}

fn unique(all: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for one in all.into_iter().take(MANY).filter(|a| !a.is_empty()) {
        if !out.contains(&one) {
            out.push(one);
        }
    }
    out
}

/// Several names as they are stored: ";One; Two". Without a ";" commas part
/// them.
pub fn author(names: &str) -> String {
    let plain = super::plain(names);
    let by = if names.contains(';') { ';' } else { ',' };
    let names: Vec<&str> = plain.split(by).map(str::trim).filter(|n| !n.is_empty()).collect();
    if names.is_empty() { String::new() } else { format!(";{}", escape(&names.join("; "))) }
}

/// Several tags as they are stored: "#one #two".
pub fn tags(all: &[String]) -> String {
    if all.is_empty() { String::new() } else { format!("#{}", all.join(" #")) }
}

impl Item {
    /// What changes when the article does.
    pub fn hash(&self) -> String {
        let some = self.attrs.get("enclosures").items().next().is_some();
        let attrs = if some { self.attrs.json() } else { String::new() };
        let all = [&*self.link, &self.title, &self.author, &self.content, &self.tags, &attrs];
        util::md5(all.concat().as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        let zone = Zone::load("America/New_York").unwrap();
        for (text, want) in [
            ("Wed, 02 Oct 2002 08:00:00", "2002-10-02T12:00:00Z"),
            ("02 Oct 2002", "2002-10-02T04:00:00Z"),
            ("2002-10-02T10:00:00", "2002-10-02T14:00:00Z"),
            ("2002-10-02 10:00:00", "2002-10-02T14:00:00Z"),
            ("2002-10-02", "2002-10-02T00:00:00Z"),
            ("2002/10/02 10:00", "2002-10-02T14:00:00Z"),
            ("Oct 2, 2002 10:00", "2002-10-02T14:00:00Z"),
            ("Wed Oct  2 10:00:00 2002", "2002-10-02T10:00:00Z"),
            ("Wed Oct 02 10:00:00 UTC 2002", "2002-10-02T10:00:00Z"),
            ("Wed, 02 October 2002 08:00:00 UTC", "2002-10-02T08:00:00Z"),
            ("Mi, 02 Okt 2002 08:00:00 +0200", "2002-10-02T06:00:00Z"),
            ("mercredi, 02 octobre 2002 08:00:00 +0200", "2002-10-02T06:00:00Z"),
            ("10/2/2002 3:04 PM", "2002-10-02T19:04:00Z"),
            ("02.10.2002 10:00", "2002-10-02T14:00:00Z"),
            ("2002-10-02 10:00:00 +0200", "2002-10-02T08:00:00Z"),
            ("2002-10-02 10:00:00 EST", "2002-10-02T15:00:00Z"),
            ("Wed, 02-Oct-02 10:00:00 GMT", "2002-10-02T10:00:00Z"),
            ("20021002T100000Z", "2002-10-02T10:00:00Z"),
            ("1033549200", "2002-10-02T09:00:00Z"),
            ("Wed 02 Oct 2002 08:00:00 GMT", "2002-10-02T08:00:00Z"),
            ("nonsense", ""),
            ("ä: ö", ""),
            ("", ""),
        ] {
            let got = moment(text, &zone).map(time::iso).unwrap_or_default();
            assert_eq!(got, want, "{text}");
        }
    }

    #[test]
    fn titles() {
        for (text, want) in [
            ("Don&#8217;t &amp; do", "Don’t & do"),
            ("<b>Bold</b> &lt;x>", "Bold <x>"),
            ("Why <template> is good", "Why <template> is good"),
            ("On <script>x</script> and <i>y</i>", "On <script>x</script> and y"),
            ("a < b </b> c <b", "a < b  c <b"),
            ("5 < 6 & 7", "5 < 6 & 7"),
        ] {
            assert_eq!(unmarked(text), want, "{text}");
        }
    }
}
