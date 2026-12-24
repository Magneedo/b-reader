//! The pages to look around: covers in lists, names, search, one book.

use anyhow::{Result, bail};
use rusqlite::ToSql;

use super::library::{self, ALL, Book, Column, GROUPS, Group, ORDERS, What, written};
use super::people::{
    self, ADMIN, ARCHIVED, DOWNLOAD, DOWNLOADED, EDIT, HOT, RANDOM, RANDOM_ROW, RATED, READ, TABLE, UPLOAD,
    VIEW,
};
use super::reader::readable;
use super::search::Asked;
use super::shelves::{self, Shelf};
use super::{Books, Db, Me, number};
use crate::html::{self, Page, esc};
use crate::http::{Req, Res, Status};
use crate::{add, clean, util};

pub const FILES: [(&str, &str, &[u8]); 4] = [
    html::SHARED[0],
    html::SHARED[1],
    ("/books.css", "text/css; charset=utf-8", include_bytes!("../web/books.css")),
    ("/books.js", "text/javascript; charset=utf-8", include_bytes!("../web/books.js")),
];

/// The lists of books besides the first page: who sees them, address, words.
const LISTS: [(i64, &str, &str); 7] = [
    (HOT, "hot", "Popular"),
    (RATED, "rated", "Top rated"),
    (RANDOM, "discover", "Discover"),
    (READ, "unread", "Unread"),
    (READ, "read", "Read"),
    (ARCHIVED, "archived", "Archived"),
    (DOWNLOADED, "download", "Downloaded"),
];

/// Text in an attribute or address of a page.
fn to(parts: &[&str]) -> String {
    parts.iter().map(|p| format!("/{}", util::encode(p))).collect()
}

/// An address on this site that came with a request, for the way back.
pub fn local(to: &str) -> &str {
    let odd = to.starts_with("//") || to.contains(['\\', '\r', '\n', '\t']);
    if to.starts_with('/') && !odd { to } else { "/" }
}

/// Goes on to `to` and says something there. A leading "!" marks bad news.
pub fn say(to: impl Into<String>, words: &str) -> Res {
    Res::redirect(to).cookie("note", &util::encode(words), None)
}

/// One mebibyte is "1.0 MB".
pub fn size(bytes: i64) -> String {
    util::size(bytes.max(0) as u64)
}

/// A form that is only a button.
pub fn button(action: &str, class: &str, more: &str, words: &str) -> String {
    format!(
        "<form method=\"post\" action=\"{action}\"><button class=\"{class}\"{more}>{words}</button></form>"
    )
}

pub fn cover(b: &Book, sizes: &str, more: &str) -> String {
    if !b.cover {
        return format!("<span class=\"blank\"><b>{}</b><i>{}</i></span>", esc(&b.title), esc(&b.by()));
    }
    let (id, v) = (b.id, b.changed / 1_000_000);
    format!(
        "<img src=\"/cover/{id}/md?v={v}\" srcset=\"/cover/{id}/sm?v={v} 180w, /cover/{id}/md?v={v} 360w, \
         /cover/{id}/lg?v={v} 720w\" sizes=\"{sizes}\" width=\"360\" height=\"540\" alt=\"\"{more}>"
    )
}

/// "★★★½" for 7 of 10.
pub fn stars(rating: i64) -> String {
    let n = rating.clamp(0, 10);
    let half = if n % 2 == 1 { "½" } else { "" };
    format!(
        "<span class=\"stars\" role=\"img\" aria-label=\"{} of 5 stars\">{}{half}<i>{}</i></span>",
        library::float(n as f64 / 2.0),
        "★".repeat(n as usize / 2),
        "★".repeat((10 - n) as usize / 2)
    )
}

/// Covers with title, author and series; `more` adds something to each.
pub fn grid(me: &Me, books: &[Book], more: &dyn Fn(&Book) -> String) -> String {
    let mut out = String::with_capacity(books.len() * 700 + 32);
    out += "<ul class=\"books\">";
    for (n, b) in books.iter().enumerate() {
        // What is in sight at once should not wait.
        let lazy = if n < 8 { "" } else { " loading=\"lazy\"" };
        let id = b.id;
        add!(out, "<li><a href=\"/book/{id}\">{}", cover(b, "(max-width: 40rem) 45vw, 11rem", lazy));
        if b.read == 1 {
            out += "<span class=\"mark\" title=\"Read\"><span class=\"off\">Read:</span>✓</span>";
        }
        add!(out, "<b>{}</b></a><small>", esc(&b.title));
        let all = b.ordered();
        let most = if me.set.authors_max == 0 { all.len() } else { me.set.authors_max };
        for (n, a) in all.iter().take(most).enumerate() {
            let comma = if n > 0 { ", " } else { "" };
            add!(out, "{comma}<a href=\"/author/stored/{}\">{}</a>", a.id, esc(&library::shown(&a.name)));
        }
        if all.len() > most {
            add!(out, " and {} more", all.len() - most);
        }
        out += "</small>";
        if let Some(s) = &b.series {
            let (name, index) = (esc(&s.name), library::float(b.index));
            add!(out, "<small><a href=\"/series/stored/{}\">{name}</a> {index}</small>", s.id);
        }
        if let Some(r) = b.rating.filter(|r| *r > 0) {
            out += &stars(r);
        }
        out += &more(b);
        out += "</li>";
    }
    out += "</ul>";
    out
}

/// The way to the other pages of a list.
pub fn pager(page: i64, pages: i64, at: &dyn Fn(i64) -> String) -> String {
    if pages < 2 {
        return String::new();
    }
    let mut out = String::from("<nav class=\"pages\" aria-label=\"Pages\">");
    if page > 1 {
        add!(out, "<a class=\"button plain\" rel=\"prev\" href=\"{}\">Back</a>", at(page - 1));
    }
    let mut last = 0;
    for n in 1..=pages {
        if n != 1 && n != pages && (n - page).abs() > 2 {
            continue;
        }
        if n > last + 1 {
            out += "<span>…</span>";
        }
        let now = if n == page { " aria-current=\"page\"" } else { "" };
        add!(out, "<a class=\"button plain\"{now} href=\"{}\">{n}</a>", at(n));
        last = n;
    }
    if page < pages {
        add!(out, "<a class=\"button plain\" rel=\"next\" href=\"{}\">Next</a>", at(page + 1));
    }
    out + "</nav>"
}

/// Where a list is.
struct Place<'a> {
    kind: &'a str,
    order: &'a str,
    id: &'a str,
    page: i64,
}

impl Books {
    /// A page in the frame of all pages. `here` is the list it belongs to.
    pub fn page(&self, db: &Db, req: &Req, me: &Me, title: &str, here: &str, body: &str) -> Result<Res> {
        let u = &me.user;
        let now = |key: &str| if key == here { " aria-current=\"page\"" } else { "" };
        let mut lists =
            format!("<nav class=\"lists\" aria-label=\"Lists\"><a href=\"/\"{}>All</a>", now("newest"));
        for (bit, key, words) in LISTS {
            if u.sees(bit) && !(u.guest() && matches!(key, "read" | "unread" | "archived" | "download")) {
                add!(lists, "<a href=\"/{key}/stored\"{}>{words}</a>", now(key));
            }
        }
        for g in GROUPS.iter().filter(|g| u.sees(g.bit)) {
            add!(lists, "<a href=\"/{}\"{}>{}</a>", g.key, now(g.key), g.title);
        }
        let shelves = shelves::all(db, me)?;
        if !shelves.is_empty() || !u.guest() {
            add!(lists, "<a href=\"/shelf\"{}>Shelves</a>", now("shelf"));
        }
        if u.sees(TABLE) && !u.guest() {
            add!(lists, "<a href=\"/table\"{}>Table</a>", now("table"));
        }
        lists += "</nav>";

        let term = if here == "search" { req.arg("query").unwrap_or_default() } else { String::new() };
        let mut bar = format!(
            "<form action=\"/search\" role=\"search\"><input type=\"search\" name=\"query\" value=\"{}\" \
             placeholder=\"Search\" aria-label=\"Search books\"></form>",
            esc(&term)
        );
        if u.guest() {
            bar += "<nav><a class=\"button\" href=\"/login\">Log in</a></nav>";
        } else {
            add!(
                bar,
                "<details class=\"menu\"><summary class=\"button\"><span class=\"line\">{}</span></summary><div>",
                esc(&u.name)
            );
            if me.set.uploading && u.may(UPLOAD) {
                bar += "<a class=\"button plain\" href=\"/upload\">Add books</a>";
            }
            bar += "<a class=\"button plain\" href=\"/me\">Profile</a>";
            if u.may(ADMIN) {
                bar += "<a class=\"button plain\" href=\"/admin\">Administration</a>";
            }
            bar += "<form method=\"post\" action=\"/logout\"><button class=\"plain\">Log out</button></form></div></details>";
        }

        let note = req.cookie("note").map(util::decode).filter(|n| !n.is_empty());
        let mut all = String::with_capacity(body.len() + 1024);
        if !here.is_empty() {
            all += &lists;
        }
        if let Some(note) = &note {
            let (class, words) = note.strip_prefix('!').map_or(("note", note.as_str()), |n| ("note bad", n));
            add!(all, "<p class=\"{class}\" role=\"status\">{}</p>", esc(words));
        }
        all += body;
        let head = html::links(&FILES) + "<link rel=\"icon\" href=\"/favicon.ico\">";
        let page = Page {
            app: me.set.title(),
            title,
            theme: me.theme(),
            head: &head,
            bar: &bar,
            body: &all,
            ..Page::default()
        };
        let res = Res::html(page.render());
        Ok(if note.is_some() { res.cookie("note", "", Some(0)) } else { res })
    }

    /// Books in a grid: /<list>/<order>/<id>/<page>.
    pub fn browse(&self, req: &Req, me: &Me, path: &[&str]) -> Result<Res> {
        let (kind, order, id, page) = match path {
            [] => ("newest", "stored", "1", 1),
            ["page", n] => ("newest", "stored", "1", number(n)?),
            [kind] => (*kind, "stored", "1", 1),
            [kind, order] => (*kind, *order, "1", 1),
            [kind, order, id] => (*kind, *order, *id, 1),
            [kind, order, id, n] => (*kind, *order, *id, number(n)?),
            _ => bail!(Status(404)),
        };
        let mut at = Place { kind, order, id, page };
        let db = self.db()?;
        if matches!(kind, "search" | "advsearch") {
            if kind == "advsearch" && (path.len() == 1 || req.query.is_empty()) {
                return self.advanced(&db, req, me, &library::shown_columns(&db, me)?);
            }
            let term = req.arg("query").unwrap_or_default();
            let title = match kind {
                "search" => format!("“{}”", util::cut(term.trim(), 60)),
                _ => "Search results".into(),
            };
            let asked = Asked::by(&db, req, me, kind)?;
            let args: Vec<_> = asked.args.iter().map(|a| (a.0.as_str(), &a.1 as &dyn ToSql)).collect();
            let what = What { filter: &asked.filter, args: &args, archived: true, ..ALL };
            return self.list(&db, req, me, &at, &title, &what);
        }
        if kind == "newest" {
            return self.list(&db, req, me, &at, "All books", &ALL);
        }
        if let Some(g) = Group::of(kind) {
            let title = match id {
                "-1" | "none" => format!("Without {}", g.title.to_lowercase()),
                id => g.name(&db, me, id)?.ok_or(Status(404))?,
            };
            let what = What { filter: &g.books(id), args: &[(":x", &id)], ..ALL };
            return self.list(&db, req, me, &at, &title, &what);
        }
        let (bit, _, title) = LISTS.iter().find(|l| l.1 == kind).ok_or(Status(404))?;
        let own = matches!(kind, "read" | "unread" | "archived" | "download");
        if !me.user.sees(*bit) || (own && me.user.guest()) {
            bail!(Status(404));
        }
        let filter = match kind {
            "rated" => library::BEST.into(),
            "read" => library::finished(me),
            "unread" => format!("NOT {}", library::finished(me)),
            "archived" => {
                "b.id IN (SELECT book_id FROM archived_book WHERE user_id = :me AND is_archived = 1)".into()
            }
            "download" => "b.id IN (SELECT book_id FROM downloads WHERE user_id = :me)".into(),
            _ => String::new(),
        };
        if kind == "discover" {
            at.order = "random";
        }
        let join = if kind == "hot" { library::DOWNLOADS } else { "" };
        let what = What { join, filter: &filter, archived: kind == "archived", ..ALL };
        self.list(&db, req, me, &at, title, &what)
    }

    fn list(&self, db: &Db, req: &Req, me: &Me, at: &Place, title: &str, what: &What) -> Result<Res> {
        let Place { kind, order, id, page } = *at;
        // An order in the address is remembered; "stored" means that one.
        let usual = match kind {
            "series" => "seriesasc",
            "hot" => "hotdesc",
            _ => "new",
        };
        let known = |key: &str| {
            let fits = match key {
                "seriesasc" | "seriesdesc" => kind == "series",
                "hotasc" | "hotdesc" => kind == "hot",
                _ => true,
            };
            ORDERS.iter().find(|o| o.0 == key && fits)
        };
        let mut views = None;
        let chosen = match known(order) {
            Some(o) => {
                if me.user.view(kind, "stored") != o.0 {
                    views = people::remember(db, me, kind, "stored", o.0)?;
                    db.commit()?;
                }
                o
            }
            None => known(me.user.view(kind, "stored")).or(known(usual)).ok_or(Status(404))?,
        };
        let total = library::count(db, me, what)?;
        let per = me.set.per_page;
        let pages = ((total + per - 1) / per).max(1);
        if page < 1 || page > pages {
            bail!(Status(404));
        }
        let sql = if order == "random" { "random()" } else { chosen.2 };
        let mut books = library::list(db, me, what, sql, per, (page - 1) * per, false)?;
        library::mark(db, me, &mut books)?;

        let query = if req.query.is_empty() { String::new() } else { format!("?{}", esc(&req.query)) };
        let at = |order: &str, page: i64| match (kind, order, id, page) {
            ("newest", "stored", _, 1) => "/".into(),
            ("newest", "stored", _, n) => format!("/page/{n}"),
            (_, _, "1", 1) if Group::of(kind).is_none() => format!("/{kind}/{order}{query}"),
            (_, _, _, 1) => format!("{}{query}", to(&[kind, order, id])),
            _ => format!("{}/{page}{query}", to(&[kind, order, id])),
        };
        let mut body = String::new();
        // A few to stumble upon.
        if kind == "newest"
            && page == 1
            && me.user.sees(RANDOM_ROW)
            && me.set.random > 0
            && total > me.set.random
        {
            let mut some = library::list(db, me, &ALL, "random()", me.set.random, 0, false)?;
            library::mark(db, me, &mut some)?;
            add!(body, "<h2 class=\"small\">Rediscover</h2>{}", grid(me, &some, &|_| String::new()));
        }
        add!(body, "<div class=\"head\"><h1>{} <span class=\"count\">{total}</span></h1>", esc(title));
        if matches!(kind, "search" | "advsearch") && total > 0 && !me.user.guest() {
            let shelves: Vec<Shelf> = shelves::all(db, me)?.into_iter().filter(|s| s.editable(me)).collect();
            if !shelves.is_empty() {
                body += "<details class=\"menu\"><summary class=\"button plain\">Shelves</summary><div>";
                for (what, words) in [("massadd", "Add to"), ("massremove", "Remove from")] {
                    for s in &shelves {
                        let action = format!("/shelf/{what}/{}?from={kind}&amp;{}", s.id, esc(&req.query));
                        body += &button(&action, "plain", "", &format!("{words} {}", esc(&s.name)));
                    }
                }
                body += "</div></details>";
            }
        }
        if matches!(kind, "search" | "advsearch") {
            let old = if kind == "advsearch" { query.as_str() } else { "" };
            add!(body, "<a class=\"button plain\" href=\"/advsearch{old}\">Search by fields</a>");
        }
        match kind {
            "discover" => body += "<a class=\"button\" href=\"/discover/stored\">Show others</a>",
            _ if total > 1 => {
                add!(
                    body,
                    "<details class=\"menu\"><summary class=\"button plain\">{}</summary><div>",
                    chosen.1
                );
                for o in ORDERS.iter().filter(|o| known(o.0).is_some()) {
                    let now = if o.0 == chosen.0 { " aria-current=\"true\"" } else { "" };
                    add!(body, "<a class=\"button plain\"{now} href=\"{}\">{}</a>", at(o.0, 1), o.1);
                }
                body += "</div></details>";
            }
            _ => {}
        }
        body += "</div>";
        if books.is_empty() {
            body += "<p class=\"empty\">No books here.</p>";
        } else {
            body += &grid(me, &books, &|_| String::new());
        }
        if order != "random" {
            body += &pager(page, pages, &|n| at(order, n));
        }
        let res = self.page(db, req, me, title, kind, &body)?;
        Ok(match views {
            Some(v) => res.cookie("views", &v, Some(365)),
            None => res,
        })
    }

    /// All authors, series, tags …
    pub fn names(&self, req: &Req, me: &Me, g: &Group) -> Result<Res> {
        if !me.user.sees(g.bit) {
            bail!(Status(404));
        }
        let db = self.db()?;
        let all = g.members(&db, me, false)?;
        let mut body = format!(
            "<div class=\"head\"><h1>{} <span class=\"count\">{}</span></h1></div>",
            g.title,
            all.len()
        );
        let without = library::count(&db, me, &What { filter: &g.books("-1"), ..ALL })?;
        if all.is_empty() && without == 0 {
            body += "<p class=\"empty\">Nothing here yet.</p>";
        }
        let books = |n: i64| format!("{n} {}", if n == 1 { "book" } else { "books" });
        if g.key == "series" {
            // A series is known by its first book.
            let firsts = library::firsts(&db, me)?;
            body += "<ul class=\"books\">";
            for (n, m) in all.iter().enumerate() {
                let none = Book { title: m.name.clone(), ..Book::default() };
                let first = m.id.parse().ok().and_then(|id: i64| firsts.get(&id)).unwrap_or(&none);
                let lazy = if n < 8 { "" } else { " loading=\"lazy\"" };
                add!(
                    body,
                    "<li><a href=\"/series/stored/{}\">{}<b>{}</b></a><small>{}</small></li>",
                    m.id,
                    cover(first, "(max-width: 40rem) 45vw, 11rem", lazy),
                    esc(&m.name),
                    books(m.books)
                );
            }
            body += "</ul>";
        } else {
            let letter = |sort: &str| match library::plain(sort).chars().next() {
                Some(c) if c.is_alphabetic() => c.to_uppercase().to_string(),
                _ => "#".into(),
            };
            // Letters only help with long lists.
            let parts = all.len() > 30 && !matches!(g.key, "ratings" | "formats");
            let mut letters: Vec<String> = vec![];
            let mut list = String::from("<ul class=\"names\">");
            let mut all = all;
            if parts {
                all.sort_by_cached_key(|m| (letter(&m.sort) == "#", library::plain(&m.sort)));
            }
            for m in &all {
                let l = letter(&m.sort);
                if parts && letters.last() != Some(&l) {
                    let id = if l == "#" { "other" } else { &l };
                    add!(list, "</ul><h2 id=\"{0}\">{1}</h2><ul class=\"names\">", esc(id), esc(&l));
                    letters.push(l);
                }
                let (to, name) = (to(&[g.key, "stored", &m.id]), esc(&m.name));
                add!(list, "<li><a href=\"{to}\">{name}</a> <span class=\"count\">{}</span></li>", m.books);
            }
            list += "</ul>";
            if parts {
                body += "<nav class=\"letters\" aria-label=\"Letters\">";
                for l in &letters {
                    let id = if l == "#" { "other" } else { l };
                    add!(body, "<a href=\"#{}\">{}</a>", esc(id), esc(l));
                }
                body += "</nav>";
            }
            body += &list.replace("<ul class=\"names\"></ul>", "");
        }
        if without > 0 && g.key != "formats" {
            let what = g.title.to_lowercase();
            add!(
                body,
                "<p><a href=\"/{}/stored/-1\">Without {what}</a> <span class=\"count\">{without}</span></p>",
                g.key
            );
        }
        self.page(&db, req, me, g.title, g.key, &body)
    }

    // ---------------------------------------------------------- one book

    pub fn book(&self, req: &Req, me: &Me, id: i64) -> Result<Res> {
        let db = self.db()?;
        let mut b = library::by_id(&db, me, id)?.ok_or(Status(404))?;
        library::mark(&db, me, std::slice::from_mut(&mut b))?;
        let u = &me.user;
        let mut out = format!(
            "<article class=\"book\"><div class=\"front\">{}</div><div>",
            cover(&b, "(max-width: 40rem) 60vw, 18rem", "")
        );
        if let Some(s) = &b.series {
            let (name, index) = (esc(&s.name), library::float(b.index));
            add!(out, "<p class=\"over\"><a href=\"/series/stored/{}\">{name}</a> · Book {index}</p>", s.id);
        }
        add!(out, "<h1>{}</h1><p class=\"by\">", esc(&b.title));
        for (n, a) in b.ordered().iter().enumerate() {
            let and = if n > 0 { ", " } else { "" };
            add!(out, "{and}<a href=\"/author/stored/{}\">{}</a>", a.id, esc(&library::shown(&a.name)));
        }
        out += "</p>";
        if let Some(r) = b.rating.filter(|r| *r > 0) {
            add!(out, "<p>{}</p>", stars(r));
        }

        // What one can do with it.
        out += "<div class=\"row acts\">";
        let mut can: Vec<&str> = vec![];
        if u.may(VIEW) {
            can = b.formats.iter().map(|f| f.kind.as_str()).filter(|k| readable(k).is_some()).collect();
            // Two ways to the same text are one too many.
            if can.contains(&"EPUB") {
                can.retain(|k| *k != "KEPUB");
            }
        }
        let verb = |kind: &str| if readable(kind) == Some("audio") { "Listen" } else { "Read now" };
        let read = |kind: &str| format!("/read/{id}/{}", kind.to_lowercase());
        match can.as_slice() {
            [] => {}
            [one] => add!(out, "<a class=\"button main\" href=\"{}\">{}</a>", read(one), verb(one)),
            all => {
                out += "<details class=\"menu\"><summary class=\"button main\">Read now</summary><div>";
                for k in all {
                    add!(out, "<a class=\"button plain\" href=\"{}\">{k}</a>", read(k));
                }
                out += "</div></details>";
            }
        }
        if u.may(DOWNLOAD) {
            let file =
                |f: &library::Format| format!("/download/{id}/{}", util::encode(&f.kind.to_lowercase()));
            match b.formats.as_slice() {
                [] => {}
                [f] => add!(
                    out,
                    "<a class=\"button\" href=\"{}\" download>Download <small>{} {}</small></a>",
                    file(f),
                    esc(&f.kind),
                    size(f.size)
                ),
                all => {
                    out += "<details class=\"menu\"><summary class=\"button\">Download</summary><div>";
                    for f in all {
                        let (to, kind) = (file(f), esc(&f.kind));
                        add!(
                            out,
                            "<a class=\"button plain\" href=\"{to}\" download>{kind} <small>{}</small></a>",
                            size(f.size)
                        );
                    }
                    out += "</div></details>";
                }
            }
        }
        if !u.guest() {
            let (press, words) = if b.read == 1 { ("true", "✓ Read") } else { ("false", "Mark as read") };
            let more = format!(" aria-pressed=\"{press}\"");
            out += &button(&format!("/ajax/toggleread/{id}"), "", &more, words);
            let all: Vec<Shelf> = shelves::all(&db, me)?.into_iter().filter(|s| s.editable(me)).collect();
            let on = shelves::with(&db, id)?;
            out += "<details class=\"menu\"><summary class=\"button\">Shelves</summary><div>";
            for s in &all {
                let there = on.contains(&s.id);
                let (what, press) = if there { ("remove", "true") } else { ("add", "false") };
                let action = format!("/shelf/{what}/{}/{id}", s.id);
                let more = format!(" aria-pressed=\"{press}\"");
                out += &button(
                    &action,
                    "plain",
                    &more,
                    &format!("{}{}", if there { "✓ " } else { "" }, esc(&s.name)),
                );
            }
            add!(
                out,
                "<a class=\"button plain\" href=\"/shelf/create?book={id}\">New shelf…</a></div></details>"
            );
            if u.sees(ARCHIVED) {
                let (press, words) = if b.archived { ("true", "Archived") } else { ("false", "Archive") };
                let more = format!(
                    " aria-pressed=\"{press}\" title=\"Archived books are hidden and leave the Kobo\""
                );
                out += &button(&format!("/ajax/togglearchived/{id}"), "", &more, words);
            }
        }
        if u.may(EDIT) {
            add!(out, "<a class=\"button\" href=\"/admin/book/{id}\">Edit</a>");
        }
        out += "</div>";

        let text = b.comment.as_deref().map(described).unwrap_or_default();
        if !text.is_empty() {
            add!(out, "<div class=\"text\">{text}</div>");
        }
        out += &self.facts(&db, me, &b)?;
        out += "</div></article>";
        self.page(&db, req, me, &b.title, "book", &out)
    }

    fn facts(&self, db: &Db, me: &Me, b: &Book) -> Result<String> {
        let mut out = String::from("<dl>");
        let mut fact = |name: &str, html: String| {
            if !html.is_empty() {
                add!(out, "<dt>{}</dt><dd>{html}</dd>", esc(name));
            }
        };
        let link = |kind: &str, id: &str, name: &str, class: &str| {
            format!("<a{class} href=\"{}\">{}</a>", to(&[kind, "stored", id]), esc(name))
        };
        let tags: Vec<String> =
            b.tags.iter().map(|t| link("category", &t.id.to_string(), &t.name, " class=\"tag\"")).collect();
        fact("Tags", tags.join(" "));
        let from: Vec<String> =
            b.publishers.iter().map(|p| link("publisher", &p.id.to_string(), &p.name, "")).collect();
        fact("Publisher", from.join(", "));
        if b.dated() {
            fact("Published", library::date(b.published));
        }
        let spoken: Vec<String> =
            b.languages.iter().map(|l| link("language", l, super::languages::name(l), "")).collect();
        fact("Language", spoken.join(", "));
        for (c, all) in library::filled(db, me, library::shown_columns(db, me)?, b)? {
            fact(&c.name, column(&c, &all));
        }
        let known: Vec<String> = b.identifiers.iter().map(|(kind, value)| identifier(kind, value)).collect();
        fact("Identifiers", known.join(", "));
        let files: Vec<String> =
            b.formats.iter().map(|f| format!("{} {}", esc(&f.kind), size(f.size))).collect();
        fact("Files", files.join(", "));
        fact("Added", library::date(b.added));
        Ok(out + "</dl>")
    }

    /// A page that does not exist or must not be seen, in the usual frame.
    pub fn wrong(&self, req: &Req, me: &Me, status: u16) -> Result<Res> {
        let words = match status {
            400 => "That request makes no sense here.",
            403 => "You may not do this.",
            _ => "There is nothing here.",
        };
        let body = format!(
            "<div class=\"empty\"><h1>{words}</h1><p><a class=\"button\" href=\"/\">All books</a></p></div>"
        );
        Ok(self.page(&self.db()?, req, me, words, "none", &body)?.code(status))
    }
}

/// A custom column's values as HTML.
fn column(c: &Column, values: &[rusqlite::types::Value]) -> String {
    let all: Vec<String> = values
        .iter()
        .map(|v| match c.kind.as_str() {
            "rating" => match v {
                rusqlite::types::Value::Integer(n) if *n > 0 => stars(*n),
                _ => String::new(),
            },
            "comments" => described(&written(c, v)),
            "bool" => (if written(c, v) == "✓" { "Yes" } else { "No" }).into(),
            _ => esc(&written(c, v)).to_string(),
        })
        .filter(|v| !v.is_empty())
        .collect();
    all.join(", ")
}

/// A description, which came from anywhere, as HTML that can do no harm.
pub fn described(html: &str) -> String {
    let link = |to: &str| clean::harmless(to).then(|| to.to_string());
    let rules = clean::Rules { link: &link, media: &|_| None, style: false, frames: false };
    if !super::edit::tagged(html) {
        // Plain text keeps its paragraphs.
        let parts = html.split("\n\n").map(str::trim).filter(|p| !p.is_empty());
        return parts.map(|p| format!("<p>{}</p>", clean::clean(p, &rules).replace('\n', "<br>"))).collect();
    }
    let out = clean::clean(html, &rules);
    if clean::words(&out).is_empty() { String::new() } else { out }
}

/// Where the numbers other people gave a book lead: kind, name, address.
const PLACES: [(&str, &str, &str); 21] = [
    ("amazon", "Amazon", "https://amazon.com/dp/"),
    ("asin", "Amazon", "https://amazon.com/dp/"),
    ("babelio", "Babelio", "https://www.babelio.com/livres/titre/"),
    ("barnesnoble", "Barnes & Noble", "https://www.barnesandnoble.com/w/"),
    ("databazeknih", "Databáze knih", "https://www.databazeknih.cz/knihy/"),
    ("doi", "DOI", "https://dx.doi.org/"),
    ("douban", "Douban", "https://book.douban.com/subject/"),
    ("ebooks", "eBooks.com", "https://www.ebooks.com/en-us/book/"),
    ("goodreads", "Goodreads", "https://www.goodreads.com/book/show/"),
    ("google", "Google Books", "https://books.google.com/books?id="),
    ("isbn", "ISBN", "https://www.worldcat.org/isbn/"),
    ("isfdb", "ISFDB", "https://www.isfdb.org/cgi-bin/pl.cgi?"),
    ("issn", "ISSN", "https://portal.issn.org/resource/ISSN/"),
    ("kobo", "Kobo", "https://www.kobo.com/ebook/"),
    ("litres", "LitRes", "https://www.litres.ru/"),
    ("lubimyczytac", "Lubimyczytać", "https://lubimyczytac.pl/ksiazka/"),
    ("olid", "Open Library", "https://openlibrary.org/books/"),
    ("openlibrary", "Open Library", "https://openlibrary.org/books/"),
    ("smashwords", "Smashwords", "https://www.smashwords.com/books/view/"),
    ("storygraph", "StoryGraph", "https://app.thestorygraph.com/books/"),
    ("wikidata", "Wikidata", "https://www.wikidata.org/wiki/"),
];

fn identifier(kind: &str, value: &str) -> String {
    let kind = kind.to_lowercase();
    let place = PLACES.iter().find(|p| p.0 == kind).map(|p| (p.1.to_string(), p.2.to_string()));
    // "amazon_de" is a shop in another country.
    let shop = kind
        .strip_prefix("amazon_")
        .filter(|c| c.len() < 7 && c.chars().all(|c| c.is_ascii_alphabetic() || c == '_'));
    let shop = shop.map(|c| {
        let end =
            if matches!(c, "uk" | "jp" | "za" | "nz") { format!("co.{c}") } else { c.replace('_', ".") };
        (format!("Amazon.{end}"), format!("https://amazon.{end}/dp/"))
    });
    let shown = if kind == "isbn" || kind == "doi" || kind == "issn" {
        format!(" {}", esc(value))
    } else {
        String::new()
    };
    match place.or(shop) {
        Some((name, at)) => {
            // Some values are paths; their slashes stay.
            let value = util::encode(value).replace("%2F", "/");
            format!("<a href=\"{at}{value}\" rel=\"noreferrer\">{}</a>{shown}", esc(&name))
        }
        None if value.starts_with("https://") || value.starts_with("http://") => {
            format!("<a href=\"{}\" rel=\"noreferrer\">{}</a>", esc(value), esc(&kind))
        }
        None => format!("{} {}", esc(&kind), esc(value)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ways_back() {
        assert_eq!(local("/book/1?x=//y"), "/book/1?x=//y");
        for bad in ["//evil.example", "https://evil.example", "/\\evil.example", "", "book", "/a\r\nb"] {
            assert_eq!(local(bad), "/", "{bad}");
        }
    }

    #[test]
    fn numbers_of_other_people() {
        assert!(
            identifier("isbn", "978\"<")
                .contains("/isbn/978%22%3C\" rel=\"noreferrer\">ISBN</a> 978&quot;&lt;")
        );
        assert!(identifier("amazon_uk", "B0").contains("https://amazon.co.uk/dp/B0"));
        assert_eq!(identifier("x<", "javascript:alert(1)"), "x&lt; javascript:alert(1)");
    }

    #[test]
    fn descriptions() {
        assert_eq!(described("a < b\n\nc\nd"), "<p>a &lt; b</p><p>c<br>d</p>");
        assert_eq!(described("<p> </p>"), "");
        let text = described("<p onclick=x>Hi <a href=\"javascript:x\">you</a><script>x</script></p>");
        assert!(text.contains("<p>Hi") && !text.contains("script") && !text.contains("onclick"), "{text}");
        assert!(stars(7).contains("★★★½<i>★</i>"));
    }
}
