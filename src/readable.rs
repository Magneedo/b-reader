//! Finds the article in a web page: Mozilla's Readability, on our own tree.

use std::collections::HashMap;

use crate::dom::{self, Dom, NONE};

const UNLIKELY: &[&str] = &[
    "-ad-",
    "ai2html",
    "banner",
    "breadcrumbs",
    "combx",
    "comment",
    "community",
    "cover-wrap",
    "disqus",
    "extra",
    "footer",
    "gdpr",
    "header",
    "legends",
    "menu",
    "related",
    "remark",
    "replies",
    "rss",
    "shoutbox",
    "sidebar",
    "skyscraper",
    "social",
    "sponsor",
    "supplemental",
    "ad-break",
    "agegate",
    "pagination",
    "pager",
    "popup",
    "yom-remote",
];
const MAYBE: &[&str] = &[
    "and", "article", "body", "column", "content", "main", "mathjax", "shadow",
];
const POSITIVE: &[&str] = &[
    "article",
    "body",
    "content",
    "entry",
    "hentry",
    "h-entry",
    "main",
    "page",
    "pagination",
    "post",
    "text",
    "blog",
    "story",
];
const NEGATIVE: &[&str] = &[
    "-ad-",
    "hidden",
    "banner",
    "combx",
    "comment",
    "com-",
    "contact",
    "footer",
    "gdpr",
    "masthead",
    "media",
    "meta",
    "outbrain",
    "promo",
    "related",
    "scroll",
    "share",
    "shoutbox",
    "sidebar",
    "skyscraper",
    "sponsor",
    "shopping",
    "tags",
    "widget",
];
const VIDEOS: &[&str] = &["youtube", "vimeo", "dailymotion", "twitch.tv"];

fn has(text: &str, words: &[&str]) -> bool {
    words.iter().any(|w| text.contains(w))
}

/// Relaxed step by step while too little text is found.
#[derive(Clone, Copy)]
struct Strictness {
    unlikely: bool,
    classes: bool,
    clean: bool,
}

/// The article's HTML, or None when the page has no text worth calling one.
pub fn extract(html: &str) -> Option<String> {
    let mut best: Option<(usize, String)> = None;
    for step in 0..4 {
        let strict = Strictness {
            unlikely: step < 1,
            classes: step < 2,
            clean: step < 3,
        };
        let mut page = Page {
            dom: dom::parse(html),
            scores: HashMap::new(),
            strict,
        };
        page.prepare();
        let Some(article) = page.grab() else { continue };
        let len = article.iter().map(|&n| page.length(n)).sum::<usize>();
        let mut out = String::new();
        article.iter().for_each(|&n| page.write(n, &mut out));
        if len >= 500 {
            return Some(out);
        }
        if best.as_ref().is_none_or(|b| len > b.0) {
            best = Some((len, out));
        }
    }
    best.filter(|b| b.0 > 0).map(|b| b.1)
}

struct Page<'a> {
    dom: Dom<'a>,
    scores: HashMap<u32, f64>,
    strict: Strictness,
}

fn is_block(n: &str) -> bool {
    matches!(
        n,
        "blockquote" | "dl" | "div" | "img" | "ol" | "p" | "pre" | "table" | "ul"
    )
}

impl Page<'_> {
    fn all(&self, top: u32, names: &[&str]) -> Vec<u32> {
        let found = self.dom.descendants(top);
        found
            .filter(|&n| names.contains(&self.dom.name(n)))
            .collect()
    }

    /// Characters of text, with white space squeezed.
    fn length(&self, n: u32) -> usize {
        let (mut len, mut space) = (0, true);
        let mut count = |text: &str| {
            for c in text.chars() {
                let white = c.is_whitespace();
                len += (!white || !space) as usize;
                space = white;
            }
        };
        count(&self.dom.node(n).text);
        self.dom
            .descendants(n)
            .for_each(|d| count(&self.dom.node(d).text));
        len - (space && len > 0) as usize
    }

    fn commas(&self, n: u32) -> usize {
        let commas = |t: &str| t.chars().filter(|c| matches!(c, ',' | '،' | '，')).count();
        self.dom
            .descendants(n)
            .map(|d| commas(&self.dom.node(d).text))
            .sum()
    }

    fn link_density(&self, n: u32) -> f64 {
        let len = self.length(n);
        if len == 0 {
            return 0.0;
        }
        let links = self.all(n, &["a"]).into_iter().map(|a| {
            let own = self.dom.attr(a, "href").is_some_and(|h| h.starts_with('#'));
            self.length(a) as f64 * if own { 0.3 } else { 1.0 }
        });
        links.sum::<f64>() / len as f64
    }

    fn weight(&self, n: u32) -> f64 {
        if !self.strict.classes {
            return 0.0;
        }
        let of = |attr| {
            let v = self.dom.attr(n, attr).unwrap_or("").to_lowercase();
            let hid = v.split_whitespace().any(|w| w == "hid");
            (has(&v, POSITIVE) as i32 - (hid || has(&v, NEGATIVE)) as i32) as f64 * 25.0
        };
        of("class") + of("id")
    }

    fn hidden(&self, n: u32) -> bool {
        let style = self.dom.attr(n, "style").unwrap_or("");
        let style: String = style.chars().filter(|c| !c.is_whitespace()).collect();
        let fallback = |c: &str| c.contains("fallback-image");
        style.contains("display:none")
            || style.contains("visibility:hidden")
            || self.dom.attr(n, "hidden").is_some()
            || self.dom.attr(n, "aria-hidden") == Some("true")
                && !self.dom.attr(n, "class").is_some_and(fallback)
    }

    fn prepare(&mut self) {
        for n in self.all(
            0,
            &["script", "style", "noscript", "template", "link", "meta"],
        ) {
            self.dom.detach(n);
        }
        // Pictures that load late keep their address in another attribute.
        for n in self.all(0, &["img"]) {
            let src = self.dom.attr(n, "src").unwrap_or("");
            if !src.is_empty() && !src.starts_with("data:") {
                continue;
            }
            let picture = |v: &str| {
                let v = v.split(['?', '#']).next().unwrap_or("").to_lowercase();
                [".jpg", ".jpeg", ".png", ".webp", ".gif", ".avif"]
                    .iter()
                    .any(|e| v.ends_with(e))
            };
            let found = self.dom.attrs(n).iter().find_map(|(name, value)| {
                let first = value.trim().split([' ', ',']).next()?;
                let named = matches!(&**name, "data-src" | "data-srcset" | "srcset");
                (name != "src" && (named || picture(first))).then(|| first.to_string())
            });
            if let Some(found) = found.filter(|f| !f.starts_with("data:") && !f.is_empty()) {
                self.dom.set_attr(n, "src", found);
            }
        }
    }

    fn start_score(&mut self, n: u32) {
        let base = match self.dom.name(n) {
            "div" => 5.0,
            "pre" | "td" | "blockquote" => 3.0,
            "address" | "ol" | "ul" | "dl" | "dd" | "dt" | "li" | "form" => -3.0,
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "th" => -5.0,
            _ => 0.0,
        };
        let score = base + self.weight(n);
        self.scores.insert(n, score);
    }

    /// The nodes that make up the article, cleaned.
    fn grab(&mut self) -> Option<Vec<u32>> {
        let body = self.dom.find(0, "body")?;
        let mut to_score = vec![];
        let mut at = Some(body);
        while let Some(n) = at {
            let name = self.dom.name(n).to_string();
            if name.is_empty() {
                at = self.dom.following(n, 0, true);
                continue;
            }
            let class = |a: &str| self.dom.attr(n, a).unwrap_or("").to_lowercase();
            let label = format!("{} {}", class("class"), class("id"));
            let role = self.dom.attr(n, "role").unwrap_or("");
            let dialog = role == "dialog" && class("aria-modal") == "true";
            let unlikely = self.strict.unlikely
                && (has(&label, UNLIKELY)
                    && !has(&label, MAYBE)
                    && self.dom.depth(n, "table") == 0
                    && self.dom.depth(n, "code") == 0
                    && !matches!(&*name, "body" | "a")
                    || matches!(
                        role,
                        "menu"
                            | "menubar"
                            | "complementary"
                            | "navigation"
                            | "alert"
                            | "alertdialog"
                            | "dialog"
                    ));
            let empty = matches!(
                &*name,
                "div" | "section" | "header" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
            ) && self.length(n) == 0
                && self
                    .all(n, &["img", "picture", "svg", "video", "iframe"])
                    .is_empty();
            if n != body && (self.hidden(n) || dialog || unlikely || empty) {
                at = self.dom.following(n, 0, false);
                self.dom.detach(n);
                continue;
            }
            let mut scored = matches!(
                &*name,
                "section" | "h2" | "h3" | "h4" | "h5" | "h6" | "p" | "td" | "pre"
            );
            if name == "div" {
                let blocks = self
                    .dom
                    .descendants(n)
                    .any(|d| is_block(self.dom.name(d)) && self.dom.name(d) != "img");
                if !blocks {
                    self.dom.nodes[n as usize].name = "p".into();
                    scored = true;
                } else if self.dom.children(n).any(|c| {
                    self.dom.name(c).is_empty() && self.dom.node(c).text.trim().len() >= 25
                }) {
                    // Loose text beside blocks counts for the div itself.
                    scored = true;
                }
            }
            if scored {
                to_score.push(n);
            }
            at = self.dom.following(n, 0, true);
        }

        for n in to_score {
            let len = self.length(n);
            if len < 25 {
                continue;
            }
            let score = 2.0 + self.commas(n) as f64 + (len / 100).min(3) as f64;
            let mut up = self.dom.node(n).parent;
            for level in 0..5 {
                if up == NONE || self.dom.node(up).parent == NONE {
                    break;
                }
                if !self.scores.contains_key(&up) {
                    self.start_score(up);
                }
                let share = [1.0, 2.0, 6.0, 9.0, 12.0][level];
                *self.scores.entry(up).or_default() += score / share;
                up = self.dom.node(up).parent;
            }
        }
        let mut ranked: Vec<(f64, u32)> = self
            .scores
            .iter()
            .map(|(n, s)| (s * (1.0 - self.link_density(*n)), *n))
            .collect();
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        ranked.truncate(5);
        self.scores.extend(ranked.iter().map(|(s, n)| (*n, *s)));

        let mut top = match ranked.first() {
            Some((_, n)) if !matches!(self.dom.name(*n), "body" | "html") => *n,
            _ => {
                self.start_score(body);
                body
            }
        };
        if top != body {
            // Several strong candidates side by side: take what holds them.
            let enclosing = |mut n: u32| {
                let mut out = vec![];
                while self.dom.node(n).parent != NONE {
                    n = self.dom.node(n).parent;
                    out.push(n);
                }
                out
            };
            let rivals: Vec<Vec<u32>> = ranked[1..]
                .iter()
                .filter(|(s, _)| s / ranked[0].0 >= 0.75)
                .map(|(_, n)| enclosing(*n))
                .collect();
            if rivals.len() >= 3 {
                let shared = enclosing(top).into_iter().find(|n| {
                    self.dom.name(*n) == "body"
                        || rivals.iter().filter(|r| r.contains(n)).count() >= 3
                });
                top = shared.filter(|&n| n != body).unwrap_or(top);
            }
            if !self.scores.contains_key(&top) {
                self.start_score(top);
            }
            // A parent that scores higher holds more of the article.
            let mut last = self.scores[&top];
            let least = last / 3.0;
            let mut up = self.dom.node(top).parent;
            while up != NONE && self.dom.name(up) != "body" {
                if let Some(&score) = self.scores.get(&up) {
                    if score < least {
                        break;
                    }
                    if score > last {
                        top = up;
                        break;
                    }
                    last = score;
                }
                up = self.dom.node(up).parent;
            }
            // An only child stands for its parent.
            loop {
                let up = self.dom.node(top).parent;
                let elements = |n| {
                    self.dom
                        .children(n)
                        .filter(|&c| !self.dom.name(c).is_empty())
                };
                if up == NONE || self.dom.name(up) == "body" || elements(up).count() != 1 {
                    break;
                }
                top = up;
            }
            if !self.scores.contains_key(&top) {
                self.start_score(top);
            }
        }

        // Siblings that look like more of the same are part of it.
        let score = self.scores.get(&top).copied().unwrap_or(0.0);
        let least = (score * 0.2).max(10.0);
        let class = self.dom.attr(top, "class").unwrap_or("").to_string();
        let parent = self.dom.node(top).parent;
        let siblings: Vec<u32> = self.dom.children(parent).collect();
        let article: Vec<u32> = siblings
            .into_iter()
            .filter(|&s| {
                if s == top {
                    return true;
                }
                if top == body || self.dom.name(s).is_empty() {
                    return false;
                }
                let same = !class.is_empty() && self.dom.attr(s, "class") == Some(&class);
                let bonus = if same { score * 0.2 } else { 0.0 };
                if self.scores.get(&s).is_some_and(|v| v + bonus >= least) {
                    return true;
                }
                let (len, density) = (self.length(s), self.link_density(s));
                self.dom.name(s) == "p"
                    && (len > 80 && density < 0.25
                        || len > 0 && len <= 80 && density == 0.0 && {
                            let text = self.dom.text(s);
                            text.contains(". ") || text.trim_end().ends_with('.')
                        })
            })
            .collect();
        article.iter().for_each(|&n| self.clean(n));
        Some(article)
    }

    fn remove(&mut self, top: u32, names: &[&str], keep: impl Fn(&Self, u32) -> bool) {
        for n in self.all(top, names) {
            if !keep(self, n) {
                self.dom.detach(n);
            }
        }
    }

    fn is_video(&self, n: u32) -> bool {
        self.dom.attrs(n).iter().any(|a| has(&a.1, VIDEOS))
    }

    fn clean(&mut self, top: u32) {
        self.conditionally(top, &["form", "fieldset"]);
        self.remove(top, &["object", "embed", "iframe"], Self::is_video);
        let never = |_: &Self, _: u32| false;
        self.remove(top, &["footer", "aside"], never);
        for n in self.dom.descendants(top).collect::<Vec<_>>() {
            let label = |a| self.dom.attr(n, a).unwrap_or("").to_lowercase();
            let label = format!("{} {}", label("class"), label("id"));
            let shares = label
                .split(|c: char| !c.is_alphanumeric())
                .any(|w| matches!(w, "share" | "sharedaddy"));
            if shares && self.length(n) < 500 {
                self.dom.detach(n);
            }
        }
        self.remove(top, &["input", "textarea", "select", "button"], never);
        self.remove(top, &["h1", "h2"], |p, n| p.weight(n) >= 0.0);
        self.conditionally(top, &["table", "ul", "ol", "div"]);
        for n in self.all(top, &["p"]) {
            let media = [
                "img", "picture", "svg", "video", "embed", "object", "iframe",
            ];
            if self.length(n) == 0 && self.all(n, &media).is_empty() {
                self.dom.detach(n);
            }
        }
    }

    /// Whether a table holds data rather than the page's layout.
    fn is_data(&self, table: u32) -> bool {
        if self.dom.attr(table, "role") == Some("presentation") {
            return false;
        }
        if self.dom.attr(table, "summary").is_some()
            || !self
                .all(
                    table,
                    &["caption", "col", "colgroup", "tfoot", "thead", "th"],
                )
                .is_empty()
        {
            return true;
        }
        if !self.all(table, &["table"]).is_empty() {
            return false;
        }
        let rows = self.all(table, &["tr"]);
        let columns = rows.iter().map(|&r| self.all(r, &["td"]).len()).max();
        let columns = columns.unwrap_or(0);
        rows.len() > 1
            && columns > 1
            && (rows.len() >= 10 || columns > 4 || rows.len() * columns > 10)
    }

    /// Removes elements that hold links, forms or adverts rather than text.
    fn conditionally(&mut self, top: u32, names: &[&str]) {
        if !self.strict.clean {
            return;
        }
        for n in self.all(top, names).into_iter().rev() {
            let name = self.dom.name(n).to_string();
            let mut up = n;
            let mut inside = name == "table" && self.is_data(n);
            while !inside && up != NONE && up != top {
                up = self.dom.node(up).parent;
                inside = up != NONE
                    && (self.dom.name(up) == "table" && self.is_data(up)
                        || matches!(self.dom.name(up), "code" | "figure"));
            }
            if inside {
                continue;
            }
            let weight = self.weight(n);
            if weight < 0.0 {
                self.dom.detach(n);
                continue;
            }
            if self.commas(n) >= 10 {
                continue;
            }
            let count = |names: &[&str]| self.all(n, names).len() as f64;
            let len = self.length(n) as f64;
            let share = |names: &[&str]| {
                let part: usize = self.all(n, names).iter().map(|&c| self.length(c)).sum();
                if len == 0.0 { 0.0 } else { part as f64 / len }
            };
            let (paragraphs, pictures) = (count(&["p"]), count(&["img"]));
            let (items, inputs) = (count(&["li"]) - 100.0, count(&["input"]));
            let headings = share(&["h1", "h2", "h3", "h4", "h5", "h6"]);
            let embeds = self.all(n, &["object", "embed", "iframe"]);
            if embeds.iter().any(|&e| self.is_video(e)) {
                continue;
            }
            let density = self.link_density(n);
            let list = matches!(&*name, "ul" | "ol") || {
                let lists: usize = self
                    .all(n, &["ul", "ol"])
                    .iter()
                    .map(|&l| self.length(l))
                    .sum();
                len > 0.0 && lists as f64 / len > 0.9
            };
            let blocks = [
                "blockquote",
                "dl",
                "div",
                "img",
                "ol",
                "p",
                "pre",
                "table",
                "ul",
                "span",
                "li",
                "td",
            ];
            let bad = pictures > 1.0 && paragraphs / pictures < 0.5 && !list
                || !list && items > paragraphs
                || inputs > (paragraphs / 3.0).floor()
                || !list
                    && headings < 0.9
                    && len < 25.0
                    && (pictures == 0.0 || pictures > 2.0)
                    && density > 0.0
                || !list && weight < 25.0 && density > 0.2
                || weight >= 25.0 && density > 0.5
                || embeds.len() == 1 && len < 75.0
                || embeds.len() > 1
                || pictures == 0.0
                    && len < 25.0
                    && !self.all(n, &blocks).iter().any(|&b| self.length(b) > 0);
            // A list of pictures is a gallery, not navigation.
            let gallery = list && pictures > 0.0 && pictures == count(&["li"]);
            if bad && !gallery {
                self.dom.detach(n);
            }
        }
    }

    /// Pages nest as deep as they like, so this keeps its own list of what is
    /// left to write: elements, and those that only miss their end.
    fn write(&self, n: u32, out: &mut String) {
        let escape = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;");
        let mut left = vec![(n, false)];
        while let Some((n, end)) = left.pop() {
            let node = self.dom.node(n);
            if end {
                *out += &format!("</{}>", node.name);
                continue;
            }
            if node.name.is_empty() {
                out.push_str(&escape(&node.text));
                continue;
            }
            *out += &format!("<{}", node.name);
            for (name, value) in self.dom.attrs(n) {
                let kept = matches!(
                    &**name,
                    "href"
                        | "src"
                        | "id"
                        | "name"
                        | "start"
                        | "width"
                        | "height"
                        | "xlink:href"
                        | "alt"
                );
                if kept {
                    *out += &format!(" {name}=\"{}\"", escape(value).replace('"', "&quot;"));
                }
            }
            out.push('>');
            if !matches!(
                &*node.name,
                "img" | "br" | "hr" | "source" | "wbr" | "col" | "embed"
            ) {
                left.push((n, true));
                let from = left.len();
                left.extend(self.dom.children(n).map(|c| (c, false)));
                left[from..].reverse();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_boxes_need_a_block_with_text() {
        let words = "Words of an article, long enough to be taken for one. ".repeat(12);
        let boxes = "<ul>Loose</ul><ul><li></li><li>Listed</li></ul>";
        let out = extract(&format!("<div><p>{words}</p>{boxes}</div>")).unwrap();
        assert!(!out.contains("Loose") && out.contains("Listed"), "{out}");
    }

    #[test]
    fn deep_pages_keep_everything() {
        let words = "Words of an article, long enough to be taken for one. ".repeat(12);
        let start = format!("<p id=\"a\">{words}</p>");
        let end =
            "<a href=\"/x?a=1&amp;b=&quot;2&quot;\">a &lt;link></a><img src=\"p.png\"><br>last";
        for tag in ["font", "blockquote"] {
            let page = |deep| format!("{start}{}{end}", format!("<{tag}>").repeat(deep));
            let whole = page(100) + &format!("</{tag}>").repeat(100);
            let out = extract(&format!("<div>{}</div>", page(100))).unwrap();
            assert!(out.contains(&whole), "{out}");
            // Too deep for a function that calls itself, on as small a stack
            // as the server's threads have.
            let html = format!("<div>{}</div>", page(6_000));
            let small = std::thread::Builder::new().stack_size(1 << 20);
            let out = small.spawn(move || extract(&html)).unwrap().join().unwrap();
            let out = out.unwrap();
            let link = "<a href=\"/x?a=1&amp;b=&quot;2&quot;\">";
            for part in [&start, link, "a &lt;link>", "<img src=\"p.png\">", "last"] {
                assert!(out.contains(part), "{tag} {part}");
            }
        }
    }
}
