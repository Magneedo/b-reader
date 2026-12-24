//! Reading in the browser. The page shows one chapter at a time in a frame
//! where nothing runs; `web/reader.js` turns its pages from outside.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use super::comic::{self, Comic};
use super::library::{self, Book, Format};
use super::opf::{self, Package};
use super::people::VIEW;
use super::{Books, Me, files, number, pages};
use crate::dom::{self, Dom, NONE};
use crate::html::{self, esc};
use crate::http::{Req, Res, Status};
use crate::sync::Change;
use crate::web::{self, At, said};
use crate::zip::Zip;
use crate::{add, text, util};

/// What the reader's page loads.
pub const FILES: [(&str, &str, &[u8]); 2] = [
    ("/reader.css", "text/css; charset=utf-8", include_bytes!("../web/reader.css")),
    ("/reader.js", "text/javascript; charset=utf-8", include_bytes!("../web/reader.js")),
];
/// What it adds to a chapter.
pub const CHAPTER: [(&str, &str, &[u8]); 1] =
    [("/chapter.css", "text/css; charset=utf-8", include_bytes!("../web/chapter.css"))];

/// A page that may hold a chapter of the same site.
const SHELL: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; \
    media-src 'self'; connect-src 'self'; frame-src 'self'; form-action 'self'; base-uri 'none'; \
    frame-ancestors 'none'";
/// Books come from anywhere: they run nothing, send nothing and load only what
/// they brought along.
const HOSTILE: &str = "default-src 'none'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; \
    font-src 'self' data:; media-src 'self'; form-action 'none'; base-uri 'none'; \
    frame-ancestors 'self'; sandbox allow-same-origin";
/// Letters of a plain text that make a part.
const PART: usize = 64 << 10;
const LARGEST_TEXT: u64 = 32 << 20;

/// The kinds a browser can show, best first, and how.
const KINDS: [(&str, &str); 14] = [
    ("EPUB", "book"),
    ("KEPUB", "book"),
    ("CBZ", "comic"),
    ("CBT", "comic"),
    ("PDF", "pdf"),
    ("TXT", "text"),
    ("M4B", "audio"),
    ("M4A", "audio"),
    ("MP3", "audio"),
    ("MP4", "audio"),
    ("OPUS", "audio"),
    ("OGG", "audio"),
    ("FLAC", "audio"),
    ("WAV", "audio"),
];

/// How the browser shows a kind of file, if it can.
pub fn readable(kind: &str) -> Option<&'static str> {
    KINDS.iter().find(|k| k.0.eq_ignore_ascii_case(kind)).map(|k| k.1)
}

impl Books {
    /// `/read/ID`, `/read/ID/EPUB`, and `/read/ID/EPUB/VERSION/…` for what is in
    /// the file. The version is only there so that browsers can keep it all.
    pub fn read(&self, req: &mut Req, me: &Me, path: &[&str]) -> Result<Res> {
        me.need(VIEW)?;
        if let ["look"] = path {
            return self.keep_look(req, me);
        }
        let [id, rest @ ..] = path else { bail!(Status(404)) };
        let mut book = library::by_id(&*self.db()?, me, number(id)?)?.ok_or(Status(404))?;
        let find = |k: &str| book.format(k).cloned().zip(readable(k));
        let found = match rest.first() {
            Some(kind) => find(kind),
            None => KINDS.iter().find_map(|k| find(k.0)),
        };
        let Some((format, how)) = found else {
            if rest.is_empty() {
                return Ok(said(format!("/library/book/{id}"), "This book has no file a browser can show."));
            }
            bail!(Status(404))
        };
        let path = self.file(&book, &format);
        let file = File::open(&path).map_err(|e| {
            eprintln!("<4>book {id}: {}: {e}", path.display());
            Status(404)
        })?;
        if let [_, _version, inside @ ..] = rest {
            let res = match (how, inside) {
                ("book", inside) => within(&Zip::of(file)?, &inside.join("/"))?,
                ("comic", [n]) => {
                    let page = Comic::open(file)?.page(number(n)? as usize)?.ok_or(Status(404))?;
                    Res::new(200, page.1, page.0)
                }
                ("text", [n]) => {
                    let (text, n) = (plain(file)?, number(n)? as usize);
                    let part = parts(&text).get(n).copied().ok_or(Status(404))?;
                    chapter(&paragraphs(part))
                }
                ("audio", ["file"]) => return Res::file(req, file, files::mime(&format.kind)),
                ("pdf", ["file"]) => {
                    // Not in the way of the browser's own viewer.
                    let res = Res::file(req, file, "application/pdf")?;
                    return Ok(res.with("Content-Security-Policy", "frame-ancestors 'none'"));
                }
                _ => bail!(Status(404)),
            };
            let res = if res.head.iter().any(|h| h.0 == "Content-Security-Policy") {
                res
            } else {
                res.with("Content-Security-Policy", HOSTILE)
            };
            return Ok(res.with("Cache-Control", "private, max-age=31536000, immutable"));
        }
        let changed = file.metadata()?.modified()?.duration_since(std::time::UNIX_EPOCH)?.as_millis();
        let base = format!("/read/{id}/{}/{changed:x}", format.kind);
        if let Some(account) = &me.account {
            crate::server().apply(account, &[Change::new(&book.doc(), "opened", "", json!(true))])?;
        }
        if how == "pdf" {
            return Ok(Res::redirect(format!("{base}/file")));
        }
        self.shell(me, &mut book, &format, how, &base, file)
    }

    /// The page around the book, with all its script needs to know.
    fn shell(&self, me: &Me, b: &mut Book, f: &Format, how: &str, base: &str, file: File) -> Result<Res> {
        let mut all = json!({
            "id": b.id, "doc": b.doc(), "title": b.title, "how": how, "base": base,
            "text": format!("/chapter.css?v={}", html::version(CHAPTER[0].2)),
        });
        let made = match how {
            "book" => contents(&Zip::of(file)?),
            "comic" => Comic::open(file).map(|c| json!({"pages": c.pages.len()})),
            "text" => plain(file).map(|t| {
                let sizes = parts(&t).into_iter().map(str::len).enumerate();
                json!({"spine": sizes.map(|(n, len)| json!([n.to_string(), len])).collect::<Vec<_>>()})
            }),
            _ => Ok(json!({})),
        };
        match made {
            Ok(Value::Object(more)) => all.as_object_mut().expect("made above").extend(more),
            other => {
                eprintln!("<4>book {}: {:#}", b.id, other.err().unwrap_or_else(|| Status(500).into()));
                let to = format!("/library/book/{}", b.id);
                return Ok(said(to, "This file is damaged. Download it and try another app."));
            }
        }
        if let Some(account) = &me.account {
            let sync = &crate::server().sync;
            let known: Vec<Value> = sync.of(account, &b.doc())?.iter().map(Change::json).collect();
            all["known"] = known.into();
            let sql = "SELECT ifnull(max(n), 0) FROM own.sync WHERE me = ?";
            all["now"] = self.db()?.query_row(sql, [account.id], |r| r.get::<_, i64>(0))?.into();
            all["look"] = account.look("reader");
        }
        let title = esc(&b.title);
        let show = match how {
            "book" | "text" => format!(
                "<iframe id=\"frame\" title=\"{title}\" sandbox=\"allow-same-origin\"></iframe>\
                 <button id=\"next\" hidden>Next chapter</button>"
            ),
            "comic" => "<div id=\"stage\" tabindex=\"-1\"></div>".into(),
            _ => format!(
                "<div id=\"player\">{}<h1>{title}</h1><p class=\"dim\">{}</p>\
                 <audio id=\"audio\" controls preload=\"metadata\" src=\"{base}/file\"></audio></div>",
                pages::cover(b, "md", ""),
                esc(&b.by())
            ),
        };
        let mut data = String::new();
        add!(data, "{}", esc(&all.to_string()));
        let body = format!(
            "<header id=\"top\"><a class=\"icon\" id=\"away\" href=\"/library/book/{}\" aria-label=\"Back\">{}</a>\
             <h1>{title}</h1><span id=\"tools\"></span></header>\
             <div id=\"book\" data-book=\"{data}\">{show}</div><p id=\"status\"></p>\
             <footer id=\"bottom\"><input type=\"range\" id=\"slider\" min=\"0\" max=\"1000\" value=\"0\" aria-label=\"Place in the book\"></footer>\
             <div id=\"picked\" role=\"toolbar\" aria-label=\"Selected text\" hidden></div>\
             <noscript><p class=\"page\">Reading here needs JavaScript. <a href=\"/download/{}/{}\">Download the book</a> instead.</p></noscript>\
             <div hidden>{}</div>",
            b.id,
            web::icon("arrow-back"),
            b.id,
            f.kind.to_lowercase(),
            ICONS.map(web::icon).concat(),
        );
        let res = web::page_with(me.account.as_ref(), At::Alone, &b.title, &body, "reading", &FILES);
        Ok(res.with("Content-Security-Policy", SHELL))
    }

    /// How somebody likes to read, for all their browsers.
    fn keep_look(&self, req: &mut Req, me: &Me) -> Result<Res> {
        let (true, Some(account)) = (req.is_post(), &me.account) else { bail!(Status(403)) };
        let body = req.body(2048)?;
        let look: Value = serde_json::from_slice(&body).map_err(|_| Status(400))?;
        if !look.is_object() {
            bail!(Status(400));
        }
        crate::server().accounts.remember(account, "reader", look)?;
        Ok(Res::empty(204))
    }
}

/// The drawings the script puts on its buttons.
const ICONS: [&str; 20] = [
    "toc",
    "search",
    "bookmark",
    "bookmark-add",
    "bookmarks",
    "text-format",
    "more-vert",
    "fullscreen",
    "undo",
    "border-color",
    "edit-note",
    "copy",
    "travel-explore",
    "close",
    "delete",
    "chevron-left",
    "chevron-right",
    "format-textdirection-r-to-l",
    "download",
    "open-in-browser",
];

// ------------------------------------------------------------------- EPUB

/// The chapters with their sizes, and the table of contents.
fn contents(zip: &Zip) -> Result<Value> {
    if zip.find("META-INF/rights.xml").is_some() {
        bail!("the book is locked");
    }
    let package = Package::read(zip)?;
    let mut places = HashMap::new();
    let mut spine = vec![];
    for item in package.spine.iter().map(|i| &package.items[*i]) {
        places.entry(item.path.as_str()).or_insert(spine.len());
        let size = zip.find(&item.path).map_or(0, |i| zip.entries[i].size);
        spine.push(json!([address(&item.path), size]));
    }
    if spine.is_empty() {
        bail!("the book has no chapters");
    }
    let d = package.dom();
    let rtl = d.find(0, "spine").and_then(|s| d.attr(s, "page-progression-direction")) == Some("rtl");
    let fixed = d.descendants(0).any(|i| {
        d.name(i) == "meta"
            && (d.attr(i, "property") == Some("rendition:layout") && d.text(i).trim() == "pre-paginated"
                || d.attr(i, "name") == Some("fixed-layout") && d.attr(i, "content") == Some("true"))
    });
    let read = |path: &str| zip.read(path).map(|data| text::decode(&data, None)).unwrap_or_default();
    let mut toc = Toc { places: &places, from: "", list: vec![] };
    let nav = package.items.iter().find(|i| i.properties.split(' ').any(|p| p == "nav"));
    let ncx = package.items.iter().find(|i| i.mime == "application/x-dtbncx+xml");
    if let Some(item) = nav {
        let page = read(&item.path);
        let d = dom::parse_xml(&page);
        toc.from = &item.path;
        let top = d.descendants(0).find(|i| d.name(*i) == "nav" && d.attr(*i, "type") == Some("toc"));
        if let Some(list) = top.and_then(|t| d.find(t, "ol")) {
            toc.nav(&d, list, 0);
        }
    }
    if let Some(item) = ncx.filter(|_| toc.list.is_empty()) {
        let page = read(&item.path);
        let d = dom::parse_xml(&page);
        toc.from = &item.path;
        if let Some(map) = d.find(0, "navMap") {
            toc.ncx(&d, map, 0);
        }
    }
    Ok(json!({"spine": spine, "toc": toc.list, "rtl": rtl, "fixed": fixed}))
}

/// The place in the spine of a file as Kobos name it: "OEBPS!Text/a.xhtml#x".
pub fn chapter_of(path: &Path, source: &str) -> Result<Option<usize>> {
    let name = source.split('#').next().unwrap_or("").replace('!', "/");
    let package = Package::read(&Zip::open(path)?)?;
    let same = |i: &usize| {
        let path = &package.items[*i].path;
        *path == name || name.ends_with(&format!("/{path}")) || path.ends_with(&format!("/{name}"))
    };
    Ok(package.spine.iter().position(same).filter(|_| !name.is_empty()))
}

struct Toc<'a> {
    places: &'a HashMap<&'a str, usize>,
    /// The file its addresses are written in.
    from: &'a str,
    /// Title, depth, chapter, the place in it.
    list: Vec<Value>,
}

impl Toc<'_> {
    fn put(&mut self, title: &str, to: Option<&str>, depth: usize) {
        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
        let place = to.and_then(|to| self.places.get(opf::join(self.from, to).as_str()));
        if let (Some(c), false, true) = (place, title.is_empty(), self.list.len() < 10_000) {
            let id = to.and_then(|t| t.split_once('#')).map_or(String::new(), |t| util::decode(t.1));
            self.list.push(json!([util::cut(&title, 300), depth, c, id]));
        }
    }

    fn nav(&mut self, d: &Dom, list: u32, depth: usize) {
        for li in d.children(list).filter(|i| d.name(*i) == "li") {
            let link = d.children(li).find(|i| matches!(d.name(*i), "a" | "span"));
            if let Some(link) = link {
                self.put(&d.text(link), d.attr(link, "href"), depth);
            }
            if let Some(more) = d.children(li).find(|i| d.name(*i) == "ol" && depth < 20) {
                self.nav(d, more, depth + 1);
            }
        }
    }

    fn ncx(&mut self, d: &Dom, top: u32, depth: usize) {
        for point in d.children(top).filter(|i| d.name(*i) == "navPoint") {
            let inside = |name| d.children(point).find(|i| d.name(*i) == name);
            let title = inside("navLabel").map_or(String::new(), |l| d.text(l));
            self.put(&title, inside("content").and_then(|c| d.attr(c, "src")), depth);
            if depth < 20 {
                self.ncx(d, point, depth + 1);
            }
        }
    }
}

/// A name in the archive as part of an address.
fn address(path: &str) -> String {
    path.split('/').map(util::encode).collect::<Vec<_>>().join("/")
}

/// A file of the book: chapters cleaned, pictures, fonts and styles as they
/// are, nothing else.
fn within(zip: &Zip, name: &str) -> Result<Res> {
    let data = zip.entry(zip.find(name).ok_or(Status(404))?)?;
    let ending = name.rsplit_once('.').map_or(String::new(), |n| n.1.to_ascii_lowercase());
    let mime = match ending.as_str() {
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "mp3" => "audio/mpeg",
        "m4a" | "mp4" => "audio/mp4",
        "ogg" => "audio/ogg",
        _ => match comic::picture(name) {
            Some(mime) => mime,
            None => {
                let start =
                    data.iter().find(|b| !matches!(b, b' ' | b'\n' | b'\r' | b'\t' | 0xef | 0xbb | 0xbf));
                if start != Some(&b'<') && !matches!(ending.as_str(), "xhtml" | "html" | "htm" | "xml") {
                    bail!(Status(404));
                }
                return Ok(chapter(&cleaned(&text::decode(&data, None))));
            }
        },
    };
    if ending == "css" {
        return Ok(Res::new(200, mime, text::decode(&data, None).into_bytes()));
    }
    Ok(Res::new(200, mime, data))
}

fn chapter(inside: &str) -> Res {
    Res::html(format!("<!DOCTYPE html>{inside}")).with("Content-Security-Policy", HOSTILE)
}

const VOID: [&str; 10] = ["area", "br", "col", "hr", "img", "link", "param", "source", "track", "wbr"];
/// Gone with all they hold.
const DROPPED: [&str; 15] = [
    "script", "noscript", "template", "iframe", "frame", "frameset", "object", "embed", "applet", "base",
    "meta", "title", "input", "select", "textarea",
];
/// Gone, but what they hold stays.
const BARE: [&str; 4] = ["#root", "html", "head", "form"];

/// A chapter without anything that acts or reaches outside the book.
fn cleaned(page: &str) -> String {
    // Most are the XML they should be; the rest are read as browsers do.
    let d = dom::complete_xml(page).unwrap_or_else(|| dom::parse(page));
    let top = d.find(0, "html").unwrap_or(0);
    let mut out = String::with_capacity(page.len() + 256);
    out += "<html";
    for name in ["lang", "dir", "class"] {
        let of = [Some(top), d.find(0, "body")].into_iter().flatten().find_map(|i| d.attr(i, name));
        if let Some(value) = of.filter(|_| name != "class").or(d.attr(top, name)) {
            add!(out, " {name}=\"{}\"", esc(value));
        }
    }
    let size = d.descendants(0).find(|i| d.name(*i) == "meta" && d.attr(*i, "name") == Some("viewport"));
    if let Some(size) = size.and_then(|m| d.attr(m, "content")) {
        add!(out, " data-size=\"{}\"", esc(size));
    }
    add!(out, "><meta charset=\"utf-8\">");
    let lower = |i: u32| d.name(i).to_ascii_lowercase();
    let mut at = d.node(0).first;
    while at != NONE {
        let node = d.node(at);
        let name = lower(at);
        let mut inside = node.first != NONE;
        if name.is_empty() {
            add!(out, "{}", esc(&node.text));
        } else if DROPPED.contains(&name.as_str()) {
            inside = false;
        } else if name == "style" {
            let style = d.text(at);
            if !style.contains("</") {
                add!(out, "<style>{style}</style>");
            }
            inside = false;
        } else if !BARE.contains(&name.as_str()) && !(name == "link" && !styles(&d, at)) {
            open(&mut out, &d, at, &name);
        }
        if inside {
            at = node.first;
            continue;
        }
        // Up to the next thing, closing what ends on the way.
        loop {
            let node = d.node(at);
            let name = lower(at);
            let skip =
                [&VOID[..], &DROPPED, &BARE, &["", "style"]].iter().any(|l| l.contains(&name.as_str()));
            if !skip {
                add!(out, "</{name}>");
            }
            at = node.next;
            if at != NONE || node.parent == 0 || node.parent == NONE {
                break;
            }
            at = node.parent;
        }
    }
    out
}

fn styles(d: &Dom, i: u32) -> bool {
    d.attr(i, "rel").is_some_and(|r| r.eq_ignore_ascii_case("stylesheet"))
}

fn open(out: &mut String, d: &Dom, i: u32, name: &str) {
    add!(out, "<{name}");
    let mut seen: Vec<String> = vec![];
    for (key, value) in d.attrs(i) {
        let key = key.to_ascii_lowercase();
        let good = key.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_:.".contains(&b));
        let acts = key.starts_with("on")
            || key.starts_with("xmlns")
            || matches!(key.as_str(), "srcdoc" | "srcset" | "action" | "formaction" | "ping" | "autofocus");
        if !good || key.is_empty() || acts || seen.contains(&key) {
            continue;
        }
        let leads =
            matches!(key.as_str(), "href" | "src" | "xlink:href" | "poster" | "data" | "background" | "cite");
        if leads && !allowed(value.trim(), name) {
            continue;
        }
        add!(out, " {key}=\"{}\"", esc(value));
        seen.push(key);
    }
    out.push('>');
}

/// Whether an address stays in the book, or is a link a reader may follow.
fn allowed(to: &str, name: &str) -> bool {
    if to.starts_with("//") || to.starts_with('\\') {
        return false;
    }
    match to.split_once(':').filter(|s| !s.0.contains(['/', '?', '#'])) {
        None => true,
        Some((scheme, rest)) => match scheme.to_ascii_lowercase().as_str() {
            "http" | "https" | "mailto" => name == "a",
            "data" => name != "a" && rest.starts_with("image/"),
            _ => false,
        },
    }
}

// ------------------------------------------------------------- plain text

fn plain(file: File) -> Result<String> {
    let mut data = vec![];
    file.take(LARGEST_TEXT).read_to_end(&mut data)?;
    Ok(text::decode(&data, None))
}

/// Pieces of a text that end with a line.
fn parts(text: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut rest = text;
    while rest.len() > PART * 3 / 2 {
        let from = rest.floor_char_boundary(PART);
        let end = rest[from..].find("\n\n").filter(|n| *n < PART).or(rest[from..].find('\n'));
        let Some(end) = end else { break };
        let (part, more) = rest.split_at(from + end + 1);
        out.push(part);
        rest = more;
    }
    out.push(rest);
    out
}

/// Paragraphs, whether each is a line or they have empty lines between them.
fn paragraphs(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(text.len() * 5 / 4);
    out += "<html><meta charset=\"utf-8\"><body>";
    let short = text.lines().filter(|l| l.len() > 100).count() * 20 < text.lines().count();
    if short && text.contains("\n\n") {
        for p in text.split("\n\n").filter(|p| !p.trim().is_empty()) {
            // Lines moved in are verse or lists and stay lines.
            let kept = p.lines().any(|l| l.starts_with([' ', '\t'])) && p.lines().count() > 1;
            let class = if kept { " class=\"lines\"" } else { "" };
            add!(out, "<p{class}>{}</p>", esc(p.trim_matches('\n')));
        }
    } else {
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            add!(out, "<p>{}</p>", esc(line.trim_end()));
        }
    }
    out + "</body></html>"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_in_a_book_acts() {
        let page = "<?xml version='1.0'?><html xmlns='http://www.w3.org/1999/xhtml' xml:lang='de'><head><title>T</title>\
            <meta name='viewport' content='width=600, height=800'/><script>x()</script><link rel='stylesheet' href='../a.css'/>\
            <link rel='prefetch' href='b'/><style>p { color: red }</style><base href='http://e/'/></head>\
            <body onload='x()' class='c'><p ID='a' onclick=\"y\">A &amp; b<br/><img src='http://e/p.png' alt='z'/>\
            <img src='../p%20q.png'/><a href='java&#115;cript:x()'>l</a><a href='c.xhtml#d'>m</a><a href='https://e/'>n</a>\
            <iframe src='x'><p>gone</p></iframe><form action='/sign-out'><input name='a'/>kept</form><svg:svg viewBox='0 0 1 1'><svg:image xlink:href='i.jpg'/></svg:svg></p></body></html>";
        assert_eq!(
            cleaned(page),
            "<html lang=\"de\" data-size=\"width=600, height=800\"><meta charset=\"utf-8\">\
             <link rel=\"stylesheet\" href=\"../a.css\"><style>p { color: red }</style>\
             <body class=\"c\"><p id=\"a\">A &amp; b<br><img alt=\"z\"><img src=\"../p%20q.png\"><a>l</a>\
             <a href=\"c.xhtml#d\">m</a><a href=\"https://e/\">n</a>kept\
             <svg viewbox=\"0 0 1 1\"><image href=\"i.jpg\"></image></svg></p></body>"
        );
        // Not XML: read as browsers do, and closed properly.
        let page = cleaned("<p>one<p>two<script>x</script><b onclick=1>c");
        assert!(page.ends_with("<body><p>one</p><p>two<b>c</b></p></body>"), "{page}");
        let deep = "<div>".repeat(100_000);
        assert!(cleaned(&deep).len() < 3_000_000);
        assert!(!cleaned("<style>&lt;/style>&lt;script></style>").contains("<script"));
    }

    #[test]
    fn plain_texts_have_parts() {
        let text = "Some words here.\n\n".repeat(12_000);
        let all = parts(&text);
        assert_eq!((all.concat() == text, all.len()), (true, 3));
        assert!(paragraphs("a\nb\n\nc <d>").ends_with("<body><p>a\nb</p><p>c &lt;d&gt;</p></body></html>"));
        assert!(paragraphs(&"x".repeat(200)).contains("<p>x"));
        assert_eq!(parts("").len(), 1);
    }
}
