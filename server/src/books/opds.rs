//! Catalogues for reading apps (OPDS): Atom feeds with the addresses, ids and
//! fields Calibre-Web gave them, so that what an app remembers stays right.

use std::net::IpAddr;
use std::sync::Arc;

use anyhow::{Result, bail};
use rusqlite::Connection;
use serde_json::{Value, json};

use super::files::{Client, Which, mime};
use super::library::{self, ALL, Book, Group, What, list, stamp, written};
use super::people::{
    self, AUTHOR, CATEGORY, DOWNLOAD, FORMAT, HOT, LANGUAGE, PUBLISHER, RANDOM, RATED, RATING, READ, RECENT,
    SERIES, User,
};
use super::{Books, Me, number, shelves};
use crate::html::esc;
use crate::http::{Req, Res, Status};
use crate::{add, clean, util};

const FEED: &str = "application/atom+xml;profile=opds-catalog";
/// Apps know the catalogue by this.
const ID: &str = "urn:uuid:2853dacf-ed79-42f5-8e8a-a7bb3d1ae6a2";
/// The most books in one answer to a search.
const FOUND: i64 = 500;
/// Checked for names nobody has, so that they take as long as real ones.
const NOBODY: &str = "scrypt:32768:8:1$nobody$";

/// The lists of the first page: who sees them, address, title, words.
const ROOMS: [(i64, &str, &str, &str); 14] = [
    (0, "books", "Books by title", "All books from A to Z"),
    (HOT, "hot", "Popular books", "Those downloaded most"),
    (RATED, "rated", "Top rated books", "Those with five stars"),
    (RECENT, "new", "New books", "Those added last"),
    (RANDOM, "discover", "Random books", "A few you may have forgotten"),
    (READ, "readbooks", "Read books", "Those you finished"),
    (READ, "unreadbooks", "Unread books", "Those still to read"),
    (AUTHOR, "author", "Authors", "Books by author"),
    (PUBLISHER, "publisher", "Publishers", "Books by publisher"),
    (CATEGORY, "category", "Categories", "Books by category"),
    (SERIES, "series", "Series", "Books by series"),
    (LANGUAGE, "language/", "Languages", "Books by language"),
    (RATING, "ratings", "Ratings", "Books by rating"),
    (FORMAT, "formats", "File types", "Books by file type"),
];

/// The entries of a page, and how many there are on all pages.
type Part = (String, i64);

fn stranger() -> Res {
    Res::text("Please log in.").code(401).with("WWW-Authenticate", "Basic realm=\"Authentication Required\"")
}

/// "2025-07-31T12:34:56+00:00"
fn iso(at: i64) -> String {
    format!("{}+00:00", stamp(at)[..19].replace(' ', "T"))
}

impl Books {
    /// Who asks, by the name and password an app sends along; without them, the
    /// guest. None: they are wrong, or there are no guests.
    fn caller(&self, req: &Req) -> Result<Option<Me>> {
        let set = self.settings();
        let sent = req.header("authorization").and_then(|h| h.split_once(' '));
        let sent = sent.filter(|s| s.0.eq_ignore_ascii_case("basic")).and_then(|s| util::unb64(s.1.trim()));
        let sent = sent.map(|s| String::from_utf8_lossy(&s).into_owned());
        let guest = people::guest(&*self.db()?, &set)?;
        let Some((name, password)) = sent.as_deref().and_then(|s| s.split_once(':')) else {
            return Ok(guest.map(|g| Me::new(g, set)));
        };
        let user = people::named(&*self.db()?, name)?;
        if user.as_ref().is_some_and(User::guest) && guest.is_some() {
            return Ok(guest.map(|g| Me::new(g, set)));
        }
        let right = self.right(user.as_ref(), password, req.from())?;
        Ok(user.filter(|_| right).map(|u| Me::new(u, set)))
    }

    /// Whether the password is this user's. Stops whoever guesses, and remembers
    /// what was right: apps send it with every request, and a check is slow on
    /// purpose.
    pub fn right(&self, user: Option<&User>, password: &str, from: IpAddr) -> Result<bool> {
        let stored = user.map_or(NOBODY, |u| &u.password);
        let sum = util::sha256(format!("{}\0{stored}\0{password}", user.map_or(0, |u| u.id)).as_bytes());
        let known = || self.known.lock().unwrap_or_else(|e| e.into_inner());
        if known().contains(&sum) {
            return Ok(true);
        }
        self.keeper.may_try(from)?;
        if !people::fits(stored, password) || user.is_none() {
            self.keeper.refused(from);
            return Ok(false);
        }
        self.keeper.welcome(from);
        let mut known = known();
        if known.len() >= 64 {
            known.remove(0);
        }
        known.push(sum);
        Ok(true)
    }

    /// Everything below /opds.
    pub fn feeds(self: &Arc<Self>, req: &mut Req, path: &[&str]) -> Result<Res> {
        let Some(me) = self.caller(req)? else { return Ok(stranger()) };
        match path {
            ["download", id, format] => {
                if !me.user.may(DOWNLOAD) {
                    return Ok(stranger());
                }
                let kobo = req.header("user-agent").is_some_and(|a| a.eq_ignore_ascii_case("kobo"));
                let client = if kobo { Client::Kobo } else { Client::Browser };
                return self.download(req, &me, number(id)?, format, client);
            }
            ["cover" | "thumb_240_240" | "cover_240_240" | "cover_90_90", id] => {
                return self.cover(req, &me, Which::Id(number(id)?), "og");
            }
            _ => {}
        }
        let db = self.db()?;
        let name = esc(&me.set.name);
        match path {
            ["osd"] => return Ok(answer(description(&me))),
            ["stats"] => {
                let count = |table: &str| {
                    library::number(&db, &format!("SELECT count(*) FROM lib.{table}"), &me, &[])
                };
                return Ok(Res::json(&json!({
                    "books": count("books")?,
                    "authors": count("authors")?,
                    "categories": count("tags")?,
                    "series": count("series")?,
                })));
            }
            _ => {}
        }
        let offset = req.arg("offset").and_then(|o| o.parse().ok()).unwrap_or(0i64).clamp(0, 1 << 40);
        let search = path.first() == Some(&"search");
        let per = if search { FOUND } else { me.set.per_page };
        let see = |bit: i64| if me.user.sees(bit) { Ok(()) } else { Err(Status(404)) };
        let books = |what: &What, order: &str| -> Result<Part> {
            let page = list(&db, &me, what, order, per, offset, true)?;
            Ok((entries(&db, &me, &page)?, library::count(&db, &me, what)?))
        };
        let links = |all: Vec<(String, String)>| -> Part {
            let mut out = String::new();
            for (title, to) in all.iter().skip(offset as usize).take(per as usize) {
                let (title, now) = (esc(title), iso(library::now()));
                add!(out, "<entry><title>{title}</title><id>{to}</id><updated>{now}</updated>");
                add!(out, "<link rel=\"subsection\" type=\"{FEED}\" href=\"{to}\"/></entry>\n");
            }
            (out, all.len() as i64)
        };
        // Lists by letter; "00" is everything.
        let letters = |list: &str, all: Vec<String>| {
            let to = |l: &str| format!("/opds/{list}/letter/{}", util::encode(l));
            let one = all.iter().filter(|l| !l.is_empty()).map(|l| (l.clone(), to(l)));
            let all = (!all.is_empty()).then(|| ("All".to_string(), to("00")));
            links(all.into_iter().chain(one).collect())
        };
        let by_title = |x: &str, order: &str| match x {
            "00" => books(&ALL, order),
            x => books(&What { filter: STARTS, args: &[(":x", &x)], ..ALL }, order),
        };
        let (body, total) = match path {
            [] => (rooms(&me), 0),
            ["books"] => {
                let sql = format!(
                    "SELECT DISTINCT upper(substr(b.sort, 1, 1)) FROM books b WHERE {} ORDER BY 1",
                    me.scope(false)
                );
                letters("books", library::rows(&db, &sql, &me, &[], |r| r.get(0))?)
            }
            ["books", "letter", x] => by_title(x, "b.sort")?,
            ["new"] => {
                see(RECENT)?;
                books(&ALL, "b.timestamp DESC")?
            }
            ["discover"] => {
                see(RANDOM)?;
                (entries(&db, &me, &list(&db, &me, &ALL, "random()", per, 0, true)?)?, 0)
            }
            ["rated"] => {
                see(RATED)?;
                books(&What { filter: library::BEST, ..ALL }, "b.timestamp DESC")?
            }
            ["hot"] => {
                see(HOT)?;
                books(&What { join: library::DOWNLOADS, ..ALL }, "d.n DESC")?
            }
            ["readbooks" | "unreadbooks"] => {
                if me.user.guest() || !me.user.sees(READ) {
                    bail!(Status(403));
                }
                let read = library::finished(&me);
                let filter = if path[0] == "readbooks" { read } else { format!("NOT {read}") };
                books(&What { filter: &filter, ..ALL }, "b.id")?
            }
            ["shelfindex"] => {
                let title =
                    |s: &shelves::Shelf| format!("{}{}", s.name, if s.public { " (Public)" } else { "" });
                let all = shelves::all(&db, &me)?;
                links(all.iter().map(|s| (title(s), format!("/opds/shelf/{}", s.id))).collect())
            }
            ["shelf", id] => match shelves::get(&db, number(id)?)?.filter(|s| s.visible(&me)) {
                Some(s) => {
                    let on =
                        What { join: shelves::BOOKS, filter: "h.shelf = :x", args: &[(":x", &s.id)], ..ALL };
                    books(&on, "h.\"order\"")?
                }
                None => Default::default(),
            },
            ["search", ..] => {
                // Some apps write the words into the path, with "+" for spaces.
                let term = match req.raw.split_once("/search/") {
                    Some((_, words)) => util::decode(&words.replace('+', " ")),
                    None => req.arg("query").unwrap_or_default(),
                };
                match library::words(&term) {
                    Some(words) => {
                        let filter = library::found(&library::shown_columns(&db, &me)?);
                        books(
                            &What { filter: &filter, args: &[(":words", &words)], archived: true, ..ALL },
                            "b.sort",
                        )?
                    }
                    None => Default::default(),
                }
            }
            [key, rest @ ..] => {
                let group = Group::of(key).ok_or(Status(404))?;
                let by_letter = matches!(*key, "author" | "category" | "series");
                match rest {
                    [] | ["letter", _] => {
                        see(group.bit)?;
                        let mut all = group.members(&db, &me, false)?;
                        if by_letter && rest.is_empty() {
                            let first =
                                |sort: &str| sort.chars().next().map(|c| c.to_ascii_uppercase().to_string());
                            let mut found: Vec<String> = all.iter().filter_map(|m| first(&m.sort)).collect();
                            found.sort();
                            found.dedup();
                            letters(key, found)
                        } else {
                            if let ["letter", x] = rest
                                && *x != "00"
                            {
                                let x = x.to_ascii_uppercase();
                                all.retain(|m| m.sort.to_ascii_uppercase().starts_with(&x));
                            }
                            let to = |id: &str| format!("/opds/{key}/{}", util::encode(id));
                            links(all.into_iter().map(|m| (m.name, to(&m.id))).collect())
                        }
                    }
                    [id] => {
                        if *key != "formats" {
                            number(id)?;
                        }
                        let filter = group.books(id);
                        let order = if *key == "series" { "b.series_index" } else { "b.timestamp DESC" };
                        books(&What { filter: &filter, args: &[(":x", id)], ..ALL }, order)?
                    }
                    _ => bail!(Status(404)),
                }
            }
        };
        let mut out = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <feed xmlns=\"http://www.w3.org/2005/Atom\" xmlns:dcterms=\"http://purl.org/dc/terms/\">\n\
             <icon>/static/favicon.ico</icon>\n<id>{ID}</id>\n<updated>{}</updated>\n\
             <title>{name}</title>\n<author><name>{name}</name></author>\n",
            iso(library::now())
        );
        let mut link = |rel: &str, to: &str, more: &str| {
            let kind = if path.is_empty() { "kind=navigation" } else { "type=feed;kind=navigation" };
            add!(out, "<link rel=\"{rel}\"{more} href=\"{}\" type=\"{FEED};{kind}\"/>\n", esc(to));
        };
        let here = if path.is_empty() { "/opds" } else { &req.raw };
        link("self", &if req.query.is_empty() { here.into() } else { format!("{here}?{}", req.query) }, "");
        link("start", "/opds", "");
        if !path.is_empty() {
            link("up", "/opds", "");
        }
        let mut args = String::new();
        for (name, value) in req.args().iter().filter(|a| a.0 != "offset") {
            add!(args, "{}={}&", util::encode(name), util::encode(value));
        }
        let page = offset / per + 1;
        let at = |offset: i64| format!("{here}?{args}offset={offset}");
        if page > 1 {
            link("first", here, "");
            link("previous", &at((page - 2) * per), "");
        }
        if page * per < total {
            link("next", &at(page * per), " title=\"Next\"");
        }
        out += "<link rel=\"search\" href=\"/opds/osd\" type=\"application/opensearchdescription+xml\"/>\n\
                <link rel=\"search\" title=\"Search\" href=\"/opds/search/{searchTerms}\" type=\"application/atom+xml\"/>\n";
        out += &body;
        out += "</feed>\n";
        Ok(answer(out))
    }

    /// One book the way the Calibre Companion app asks for it.
    pub fn companion(&self, req: &Req, uuid: &str) -> Result<Res> {
        let Some(me) = self.caller(req)? else { return Ok(stranger()) };
        let found = library::one(&*self.db()?, &me, "instr(b.uuid, lower(:x))", &uuid, true)?;
        let Some(b) = found else { return Ok(Res::text("")) };
        let time = |at: i64| stamp(at).trim_end_matches(".000000").to_string();
        let file = |kind: &str| format!("/opds/download/{}/{}/", b.id, kind.to_lowercase());
        let files = |all: &[library::Format]| -> Value {
            all.iter()
                .map(|f| (f.kind.to_lowercase(), file(&f.kind).into()))
                .collect::<serde_json::Map<_, _>>()
                .into()
        };
        let about = |f: &library::Format| json!({"mtime": time(b.changed), "size": f.size, "path": ""});
        let cover = format!("/opds/cover/{}", b.id);
        Ok(Res::json(&json!({
            "application_id": b.id,
            "uuid": b.uuid,
            "title": b.title,
            "title_sort": b.sort,
            "authors": b.ordered().iter().map(|a| library::shown(&a.name)).collect::<Vec<_>>(),
            "author_sort": b.author_sort,
            "series": null,
            "series_index": b.series.as_ref().map(|_| format!("{:?}", b.index)),
            "tags": b.tags.iter().map(|t| &t.name).collect::<Vec<_>>(),
            "languages": b.languages,
            "rating": b.rating.map_or(json!(0.0), |r| json!(format!("{r}.0"))),
            "comments": b.comment.as_deref().unwrap_or(""),
            "pubdate": time(b.published),
            "timestamp": time(b.added),
            "last_modified": time(b.changed),
            "cover": cover,
            "thumbnail": cover,
            "formats": b.formats.iter().map(|f| &f.kind).collect::<Vec<_>>(),
            "format_metadata":
                b.formats.iter().map(|f| (f.kind.clone(), about(f))).collect::<serde_json::Map<_, _>>(),
            "main_format": files(&b.formats[..b.formats.len().min(1)]),
            "other_formats": files(b.formats.get(1..).unwrap_or(&[])),
        })))
    }
}

/// The condition for titles that begin with `:x`.
const STARTS: &str = "upper(substr(b.sort, 1, length(:x))) = upper(:x)";

fn answer(mut xml: String) -> Res {
    // XML has no place for these, not even escaped.
    let odd = |c: char| (c < ' ' && !matches!(c, '\n' | '\t' | '\r')) || matches!(c, '\u{fffe}' | '\u{ffff}');
    if xml.contains(odd) {
        xml.retain(|c| !odd(c));
    }
    Res::xml("application/atom+xml; charset=utf-8", xml).with("Cache-Control", "private, no-cache")
}

/// The first page.
fn rooms(me: &Me) -> String {
    let mut out = String::new();
    let now = iso(library::now());
    let all = ROOMS.iter().filter(|r| me.user.sees(r.0) && (r.0 != READ || !me.user.guest()));
    for (_, path, title, words) in all.chain([&(0, "shelfindex", "Shelves", "Books by shelf")]) {
        add!(
            out,
            "<entry><title>{title}</title><id>/opds/{path}</id><updated>{now}</updated>\
             <link href=\"/opds/{path}\" type=\"{FEED}\"/><content type=\"text\">{words}</content></entry>\n"
        );
    }
    out
}

/// How to search, for programs.
fn description(me: &Me) -> String {
    let name = esc(&me.set.name);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <OpenSearchDescription xmlns=\"http://a9.com/-/spec/opensearch/1.1/\">\n\
         <ShortName>{name}</ShortName>\n<LongName>{name}</LongName>\n<Description>Books of {name}</Description>\n\
         <Url type=\"text/html\" template=\"/opds/search/{{searchTerms}}\"/>\n\
         <Url type=\"application/atom+xml\" template=\"/opds/search?query={{searchTerms}}\"/>\n\
         <SyndicationRight>open</SyndicationRight>\n<Language>en-EN</Language>\n\
         <OutputEncoding>UTF-8</OutputEncoding>\n<InputEncoding>UTF-8</InputEncoding>\n\
         </OpenSearchDescription>\n"
    )
}

/// The books of a page. Apps read the lines of the description, so each fact
/// has one of its own.
fn entries(db: &Connection, me: &Me, books: &[Book]) -> Result<String> {
    let mut columns = vec![];
    for c in library::shown_columns(db, me)? {
        let values = library::values(db, me, &c, books)?;
        columns.push((c, values));
    }
    let mut out = String::with_capacity(books.len() * 1536);
    for b in books {
        let (id, changed) = (b.id, iso(b.changed));
        add!(out, "<entry>\n<title>{}</title>\n<id>urn:uuid:{}</id>\n", esc(&b.title), esc(&b.uuid));
        add!(out, "<updated>{changed}</updated>\n");
        for a in b.ordered() {
            add!(out, "<author><name>{}</name></author>\n", esc(&library::shown(&a.name)));
        }
        if let Some(p) = b.publishers.first() {
            add!(out, "<publisher><name>{}</name></publisher>\n", esc(&p.name));
        }
        add!(out, "<published>{}</published>\n", iso(b.published));
        for l in &b.languages {
            add!(out, "<dcterms:language>{}</dcterms:language>\n", esc(l));
        }
        for t in &b.tags {
            let tag = esc(&t.name);
            add!(
                out,
                "<category scheme=\"http://www.bisg.org/standards/bisac_subject/index.html\" \
                 term=\"{tag}\" label=\"{tag}\"/>\n"
            );
        }
        out += "<content type=\"xhtml\"><div xmlns=\"http://www.w3.org/1999/xhtml\">\n";
        if let Some(r) = b.rating {
            add!(out, "RATING: {}<br/>\n", "★".repeat((r / 2).clamp(0, 5) as usize));
        }
        if !b.tags.is_empty() {
            let tags: Vec<&str> = b.tags.iter().map(|t| t.name.as_str()).collect();
            add!(out, "TAGS: {}<br/>\n", esc(&tags.join(", ")));
        }
        if let Some(s) = &b.series {
            let index = format!("{:.2}", b.index);
            add!(out, "SERIES: {} [{}]<br/>\n", esc(&s.name), index.trim_end_matches(".00"));
        }
        for (c, values) in &columns {
            let Some(values) = values.get(&id) else { continue };
            let all: Vec<String> = values.iter().map(|v| written(c, v)).collect();
            let mut text = all.join(", ");
            if c.kind == "comments" {
                text = clean::words(&text);
            }
            add!(out, "{}: {}<br/>\n", esc(&c.name), esc(&text));
        }
        if let Some(text) = &b.comment {
            add!(out, "<p>{}</p>\n", esc(text));
        }
        out += "</div></content>\n";
        if b.cover {
            for rel in ["image", "image/thumbnail"] {
                add!(
                    out,
                    "<link rel=\"http://opds-spec.org/{rel}\" href=\"/opds/cover/{id}\" type=\"image/jpeg\"/>\n"
                );
            }
        }
        for f in &b.formats {
            let kind = f.kind.to_lowercase();
            add!(
                out,
                "<link rel=\"http://opds-spec.org/acquisition\" href=\"/opds/download/{id}/{}/\" length=\"{}\" \
                 title=\"{}\" mtime=\"{changed}\" type=\"{}\"/>\n",
                util::encode(&kind),
                f.size,
                esc(&f.kind),
                mime(&kind)
            );
        }
        out += "</entry>\n";
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn odd_letters_stay_out() {
        let crate::http::Out::Bytes(b) = answer("a\u{b}b\n\u{ffff}ü".into()).body else { panic!() };
        assert_eq!(b, "ab\nü".as_bytes());
        assert_eq!(iso(0), "1970-01-01T00:00:00+00:00");
    }
}
