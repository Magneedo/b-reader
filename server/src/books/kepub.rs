//! Makes KEPUBs: EPUBs whose pages carry numbered spans around sentences and
//! pictures. A Kobo keeps its place in a book by those numbers, so they follow
//! the usual rule: a new paragraph counts in the first number, a new sentence
//! in the second. Apart from the spans, a page stays as it is.

use std::borrow::Cow;
use std::collections::HashSet;
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use anyhow::Result;

use super::opf::Package;
use super::tags::{Kind, Piece, pieces};
use crate::add;
use crate::dom;
use crate::html::esc;
use crate::zip::{Entry, Writer, Zip, damaged};

/// What Kobo's own books say in every page; without it pages begin lower.
const STYLE: &str = "<style type=\"text/css\" class=\"kobostylehacks\">\
    div#book-inner { margin-top: 0; margin-bottom: 0;}</style>";
/// All pages of a book, unpacked; long books have a few MB.
const MOST: u64 = 256 << 20;
const TITLE_PAGE: &str = "kobo-title.xhtml";
/// Left behind by other programs.
const LITTER: [&str; 4] =
    ["META-INF/calibre_bookmarks.txt", "iTunesMetadata.plist", "__MACOSX/", ".DS_Store"];

/// Elements that never have content; HTML writes them without a slash.
const EMPTY: [&str; 14] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track",
    "wbr",
];
/// Elements that begin a paragraph.
const BLOCKS: [&str; 10] = ["p", "ol", "ul", "table", "h1", "h2", "h3", "h4", "h5", "h6"];
/// Elements whose text gets no spans.
const BARE: [&str; 11] =
    ["pre", "svg", "math", "script", "style", "video", "audio", "textarea", "title", "xmp", "iframe"];

pub fn convert(from: &Path, to: File) -> Result<()> {
    let zip = Zip::open(from)?;
    if zip.find("META-INF/rights.xml").is_some() {
        return Err(damaged("the book is locked"));
    }
    let package = Package::read(&zip)?;
    let pages: HashSet<&str> = package.items.iter().filter(|i| i.page()).map(|i| i.path.as_str()).collect();
    let size = |e: &Entry| if pages.contains(e.name.as_str()) { e.size } else { 0 };
    if zip.entries.iter().map(size).fold(0, u64::saturating_add) > MOST {
        return Err(damaged("the book is too large"));
    }
    let first = package.spine.first().map(|i| package.items[*i].path.as_str()).unwrap_or("");
    let first = zip.read_text(first).map_or(String::new(), |text| {
        let bare = needs_title(first, &text);
        if bare { title_page(&package) } else { String::new() }
    });
    let mut out = Writer::new(BufWriter::new(to));
    out.add("mimetype", b"application/epub+zip", false)?;
    for (i, e) in zip.entries.iter().enumerate() {
        let name = e.name.as_str();
        let litter = LITTER.iter().any(|l| name.starts_with(l) || name.ends_with(l));
        if name == "mimetype" || name.ends_with('/') || litter || zip.find(name) != Some(i) {
            continue;
        }
        if name == package.name {
            out.add(name, listed(&package.text, !first.is_empty()).as_bytes(), true)?;
        } else if pages.contains(name) {
            out.add(name, page(&zip.text(i)?).as_bytes(), true)?;
        } else {
            out.copy(&zip, i)?;
        }
    }
    if !first.is_empty() {
        out.add(&super::opf::join(&package.name, TITLE_PAGE), first.as_bytes(), true)?;
    }
    out.finish()?.into_inner().map_err(|e| e.into_error())?;
    Ok(())
}

/// Kobos show the first page of a book without margins, which is meant for a
/// cover. A book that starts with text gets a title page in front.
fn needs_title(name: &str, page: &str) -> bool {
    let name = name.rsplit('/').next().unwrap_or("").to_lowercase();
    let picture =
        |p: Piece| matches!(p.kind, Kind::Open | Kind::Empty) && matches!(p.name, "img" | "svg" | "image");
    !name.contains("cover") && !name.contains("title") && !pieces(page).any(picture)
}

fn title_page(package: &Package) -> String {
    let d = package.dom();
    let word = |name: &str| d.find(0, name).map_or(String::new(), |i| d.text(i).trim().to_string());
    let (title, by) = (word("title"), word("creator"));
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<html xmlns=\"http://www.w3.org/1999/xhtml\"><head>\
         <title>{0}</title></head><body style=\"text-align: center\"><h1 style=\"margin-top: 4em\">{0}</h1>\
         <p>{1}</p></body></html>",
        esc(&title),
        esc(&by)
    )
}

/// The package file with its cover marked the way Kobos look for it, and with
/// the title page.
fn listed(opf: &str, title: bool) -> String {
    let cover = pieces(opf).find(|p| p.name == "meta" && p.attr("name").as_deref() == Some("cover"));
    let cover = cover.and_then(|p| p.attr("content")).unwrap_or_default();
    let mut out = String::with_capacity(opf.len() + 300);
    for p in pieces(opf) {
        let prefix = p.prefix();
        if p.name == "item"
            && !cover.is_empty()
            && p.attr("id").as_ref() == Some(&cover)
            && p.attr("properties").is_none()
        {
            let end = p.text.trim_end_matches(['/', '>']);
            out += end.trim_end();
            out += " properties=\"cover-image\"";
            out += &p.text[end.len()..];
            continue;
        }
        if title && p.is(Kind::Close, "manifest") {
            add!(
                out,
                "<{prefix}item id=\"kobo-title\" href=\"{TITLE_PAGE}\" media-type=\"application/xhtml+xml\"/>"
            );
        }
        out += p.text;
        if title && p.is(Kind::Open, "spine") {
            add!(out, "<{prefix}itemref idref=\"kobo-title\"/>");
        }
    }
    out
}

/// A page with its spans. One that has them already stays as it is.
fn page(text: &str) -> String {
    if text.contains("koboSpan") || text.contains("id=\"book-inner\"") {
        return text.to_string();
    }
    let has = |a: &str| a.to_ascii_lowercase().contains("charset") || a.contains("encoding=");
    let mut head = String::new();
    if !has(&text[..text.floor_char_boundary(1024)]) {
        head += "<meta charset=\"UTF-8\"/>";
    }
    head += STYLE;
    // Without a document type for XHTML, `&nbsp;` means nothing.
    let strict = !text.contains("//DTD XHTML");
    let mut out = String::with_capacity(text.len() * 2);
    let mut open: Vec<&str> = vec![];
    let (mut body, mut bare) = (false, 0);
    let mut count = Count::default();
    for p in pieces(text) {
        let written = body && bare == 0;
        let any = |list: &[&str]| list.iter().any(|n| p.name.eq_ignore_ascii_case(n));
        match p.kind {
            Kind::Text if written => {
                let inside = open.last().is_some_and(|o| o.eq_ignore_ascii_case("p"));
                if !inside && blank(p.text) {
                    out += &spelled(p.text, strict);
                    continue;
                }
                for part in sentences(p.text) {
                    add!(
                        out,
                        "<span class=\"koboSpan\" id=\"kobo.{}\">{}</span>",
                        count.next(),
                        spelled(part, strict)
                    );
                }
            }
            Kind::Open | Kind::Empty => {
                if written && any(&BLOCKS) {
                    count.fresh = true;
                }
                if p.is(Kind::Open, "body") && !body {
                    body = true;
                    if !head.is_empty() {
                        add!(out, "<head><title></title>{}</head>", std::mem::take(&mut head));
                    }
                    out += p.text;
                    out += "<div id=\"book-columns\"><div id=\"book-inner\">";
                    open.push(p.name);
                    continue;
                }
                if p.kind == Kind::Open && !any(&EMPTY) {
                    open.push(p.name);
                    if bare == 0 && any(&BARE) {
                        bare = open.len();
                    }
                    out += p.text;
                    continue;
                }
                let picture = written && p.name.eq_ignore_ascii_case("img");
                if picture {
                    count.fresh = true;
                    add!(out, "<span class=\"koboSpan\" id=\"kobo.{}\">", count.next());
                }
                match p.text.strip_suffix("/>") {
                    Some(_) => out += p.text,
                    None => add!(out, "{}/>", p.text.trim_end_matches('>')),
                }
                if picture {
                    out += "</span>";
                }
            }
            Kind::Close => {
                // Tags left open are closed, and those never opened dropped:
                // the reader takes only pages that are well-formed.
                let known = open.iter().rev().take(200).position(|o| o.eq_ignore_ascii_case(p.name));
                let Some(up) = known else { continue };
                for name in open.drain(open.len() - up..).rev() {
                    add!(out, "</{name}>");
                }
                open.pop();
                if open.len() < bare {
                    bare = 0;
                }
                if p.is(Kind::Close, "head") {
                    out += &std::mem::take(&mut head);
                }
                if p.is(Kind::Close, "body") {
                    out += "</div></div>";
                    body = false;
                }
                out += p.text;
            }
            Kind::Other if p.text.starts_with("<?xml ") && !p.text.to_ascii_lowercase().contains("utf-8") => {
                out += "<?xml version=\"1.0\" encoding=\"UTF-8\"?>";
            }
            _ => out += p.text,
        }
    }
    for name in open.into_iter().rev() {
        if body && name.eq_ignore_ascii_case("body") {
            out += "</div></div>";
        }
        add!(out, "</{name}>");
    }
    out
}

/// The numbers of the spans.
#[derive(Default)]
struct Count {
    paragraph: u32,
    sentence: u32,
    /// The next span begins a paragraph.
    fresh: bool,
}

impl Count {
    fn next(&mut self) -> String {
        if std::mem::take(&mut self.fresh) {
            self.paragraph += 1;
            self.sentence = 0;
        }
        self.sentence += 1;
        format!("{}.{}", self.paragraph, self.sentence)
    }
}

/// The characters of a text with their places, character references decoded.
fn letters(text: &str) -> impl Iterator<Item = (usize, char)> + '_ {
    let mut at = 0;
    std::iter::from_fn(move || {
        let rest = &text[at..];
        let c = rest.chars().next()?;
        let (from, mut size, mut means) = (at, c.len_utf8(), c);
        if c == '&'
            && let Some(end) = rest.bytes().take(32).position(|b| b == b';')
        {
            let decoded = dom::unescape(&rest[..=end], false);
            if let Some(d) = decoded.chars().next().filter(|_| decoded.len() <= end) {
                (size, means) = (end + 1, d);
            }
        }
        at += size;
        Some((from, means))
    })
}

fn blank(text: &str) -> bool {
    letters(text).all(|l| l.1.is_whitespace())
}

/// Cuts behind ".", "!" or "?", at most one closing quote, and white space.
fn sentences(text: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut start = 0;
    // 1: behind the mark, 2: behind the quote, 3: behind the space.
    let mut state = 0;
    for (at, c) in letters(text) {
        let space = matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c');
        if state == 3 && !space {
            out.push(&text[start..at]);
            start = at;
        }
        state = match c {
            _ if space && state > 0 => 3,
            '.' | '!' | '?' => 1,
            '\'' | '"' | '”' | '’' | '“' | '…' if state == 1 => 2,
            _ => 0,
        };
    }
    out.push(&text[start..]);
    out
}

/// Names of characters that only HTML knows, as the characters themselves.
fn spelled(text: &str, strict: bool) -> Cow<'_, str> {
    if !strict || !text.contains('&') {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    for (i, part) in text.split('&').enumerate() {
        if i == 0 {
            out += part;
            continue;
        }
        let name = part.split(';').next().unwrap_or("");
        let known = name.starts_with('#') || matches!(name, "amp" | "lt" | "gt" | "quot" | "apos");
        let whole = format!("&{part}");
        match name.len() < part.len() && known {
            true => out += &whole,
            // A lone "&" is no better.
            false => match dom::unescape(&whole, false) {
                same if same == whole => out += &format!("&amp;{part}"),
                other => out += &esc(&other).to_string(),
            },
        }
    }
    out.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(text: &str) -> String {
        let all = page(&format!("<html><head><title>T</title></head><body>{text}</body></html>"));
        let start = all.find("book-inner\">").unwrap() + 12;
        let inner = &all[start..all.find("</div></div></body></html>").unwrap()];
        inner.replace("<span class=\"koboSpan\" id=\"kobo.", "[").replace("\">", "|").replace("</span>", "]")
    }

    #[test]
    fn spans() {
        assert_eq!(body("a. b<p>c</p>"), "[0.1|a. ][0.2|b]<p>[1.1|c]</p>");
        assert_eq!(
            body("<ol><li><p>x</p></li><li>y</li></ol>"),
            "<ol><li><p>[1.1|x]</p></li><li>[1.2|y]</li></ol>"
        );
        assert_eq!(
            body("<p>q <img src='i'/> r</p> <p> </p>"),
            "<p>[1.1|q ][2.1|<img src='i'/>][2.2| r]</p> <p>[3.1| ]</p>"
        );
        assert_eq!(body("<pre>a. <p>b</p></pre><p>c</p>"), "<pre>a. <p>b</p></pre><p>[1.1|c]</p>");
        assert_eq!(body("<div>&#160;</div><!-- a. b -->"), "<div>&#160;</div><!-- a. b -->");
    }

    #[test]
    fn cuts() {
        let cut = |t| sentences(t).join("|");
        assert_eq!(cut("“A?” b 'c!' d.&#8221; e"), "“A?” |b 'c!' |d.&#8221; |e");
        assert_eq!(cut("U.S.A. is 3.14.\u{a0}x… y…. z.) w.’” v"), "U.S.A. |is 3.14.\u{a0}x… y…. |z.) w.’” v");
        assert_eq!(cut("no. \n "), "no. \n ");
        assert_eq!(cut(""), "");
    }

    #[test]
    fn repairs() {
        assert_eq!(
            body("<p>a<br>b</i><ul><li>c</ul>&nbsp;&amp;& <x>"),
            "<p>[1.1|a]<br/>[1.2|b]<ul><li>[2.1|c]</li></ul>[2.2|\u{a0}&amp;&amp; ]<x></x></p>"
        );
        let latin = page("<?xml version='1.0' encoding='iso-8859-1'?><html><body>x</body></html>");
        assert!(
            latin.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?><html><head><title></title><style")
        );
        let done = "<html><body><span class=\"koboSpan\">a</span></body></html>";
        assert_eq!(page(done), done);
    }

    #[test]
    fn packages() {
        let opf = "<package><metadata><meta name=\"cover\" content=\"c\"/></metadata><manifest><item id=\"c\" href=\"c.jpg\"/>\
            </manifest><spine><itemref idref=\"a\"/></spine></package>";
        let new = listed(opf, true);
        assert!(
            new.contains("<item id=\"c\" href=\"c.jpg\" properties=\"cover-image\"/><item id=\"kobo-title\"")
        );
        assert!(new.contains("<spine><itemref idref=\"kobo-title\"/><itemref idref=\"a\"/>"));
        assert!(
            needs_title("a/x.xhtml", "<p>a</p>")
                && !needs_title("a/Cover.xhtml", "")
                && !needs_title("x", "<img/>")
        );
    }
}
