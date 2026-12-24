//! Shelves: lists of books people make, for themselves or for all. A Kobo
//! calls them collections.

use std::collections::{HashMap, HashSet};

use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::library::{self, ALL, Book, ORDERS, What, moment, now, stamp};
use super::pages::{self, button, cover, grid, say};
use super::search::{Asked, without};
use super::{Books, Db, Me, number, people, uuid4};
use crate::add;
use crate::html::esc;
use crate::http::{Req, Res, Status};

#[derive(Clone, Debug, Default)]
pub struct Shelf {
    pub id: i64,
    pub uuid: String,
    pub name: String,
    pub public: bool,
    pub owner: i64,
    pub kobo: bool,
    pub created: i64,
    pub changed: i64,
}

const FIELDS: &str = "h.id, h.uuid, h.name, h.is_public, h.user_id, h.kobo_sync, h.created, h.last_modified";

/// Joins the books of shelves, `h.shelf`, to a list.
pub const BOOKS: &str = "JOIN book_shelf_link h ON h.book_id = b.id";

impl Shelf {
    fn row(r: &Row) -> rusqlite::Result<Shelf> {
        let text = |i: usize| Ok::<_, rusqlite::Error>(r.get::<_, Option<String>>(i)?.unwrap_or_default());
        let number = |i: usize| Ok::<_, rusqlite::Error>(r.get::<_, Option<i64>>(i)?.unwrap_or(0));
        Ok(Shelf {
            id: r.get(0)?,
            uuid: text(1)?,
            name: text(2)?,
            public: number(3)? != 0,
            owner: number(4)?,
            kobo: number(5)? != 0,
            created: moment(&text(6)?),
            changed: moment(&text(7)?),
        })
    }

    pub fn visible(&self, me: &Me) -> bool {
        self.public || (self.owner == me.user.id && !me.user.guest())
    }

    pub fn editable(&self, me: &Me) -> bool {
        match self.public {
            true => me.user.may(people::PUBLIC_SHELVES),
            false => self.owner == me.user.id && !me.user.guest(),
        }
    }
}

pub fn get(db: &Connection, id: i64) -> Result<Option<Shelf>> {
    let sql = format!("SELECT {FIELDS} FROM shelf h WHERE h.id = ?");
    Ok(db.prepare_cached(&sql)?.query_row([id], Shelf::row).optional()?)
}

/// The shelves this visitor may look at, by name.
pub fn all(db: &Connection, me: &Me) -> Result<Vec<Shelf>> {
    let sql =
        format!("SELECT {FIELDS} FROM shelf h WHERE h.is_public = 1 OR h.user_id = ? ORDER BY h.name, h.id");
    let mut stmt = db.prepare_cached(&sql)?;
    let all: Vec<Shelf> = stmt.query_map([me.user.id], Shelf::row)?.collect::<rusqlite::Result<_>>()?;
    Ok(all.into_iter().filter(|s| s.visible(me)).collect())
}

pub fn create(db: &Connection, me: &Me, name: &str, public: bool, kobo: bool) -> Result<Shelf> {
    let at = stamp(now());
    db.execute(
        "INSERT INTO shelf (uuid, name, is_public, user_id, kobo_sync, created, last_modified)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
        params![uuid4(), name, public, me.user.id, kobo, at, at],
    )?;
    Ok(get(db, db.last_insert_rowid())?.unwrap_or_default())
}

/// Removes a shelf and leaves a note for its owner's Kobo.
pub fn delete(db: &Connection, shelf: &Shelf) -> Result<()> {
    db.execute("DELETE FROM book_shelf_link WHERE shelf = ?", [shelf.id])?;
    db.execute("DELETE FROM shelf WHERE id = ?", [shelf.id])?;
    db.execute(
        "INSERT INTO shelf_archive (uuid, user_id, last_modified) VALUES (?, ?, ?)",
        params![shelf.uuid, shelf.owner, stamp(now())],
    )?;
    Ok(())
}

/// Puts a book at the end. False when it was there.
pub fn add(db: &Connection, shelf: i64, book: i64) -> Result<bool> {
    let at = stamp(now());
    let added = db
        .prepare_cached(
            "INSERT INTO book_shelf_link (book_id, \"order\", shelf, date_added)
             SELECT ?1, (SELECT ifnull(max(\"order\"), 0) + 1 FROM book_shelf_link WHERE shelf = ?2), ?2, ?3
             WHERE NOT EXISTS (SELECT 1 FROM book_shelf_link WHERE shelf = ?2 AND book_id = ?1)",
        )?
        .execute(params![book, shelf, at])?;
    touch(db, shelf)?;
    Ok(added > 0)
}

/// The shelves a book is on.
pub fn with(db: &Connection, book: i64) -> Result<HashSet<i64>> {
    let mut stmt = db.prepare_cached("SELECT shelf FROM book_shelf_link WHERE book_id = ?")?;
    Ok(stmt.query_map([book], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
}

/// Adds all books of a search, or takes them away.
fn mass(db: &Connection, me: &Me, shelf: i64, asked: &Asked, add: bool) -> Result<()> {
    let which = format!("SELECT b.id FROM books b WHERE {} AND {}", me.scope(true), asked.filter);
    let sql = match add {
        true => format!(
            "INSERT INTO book_shelf_link (book_id, \"order\", shelf, date_added)
             SELECT b.id, (SELECT ifnull(max(\"order\"), 0) FROM book_shelf_link WHERE shelf = :shelf)
                 + row_number() OVER (ORDER BY b.sort, b.id), :shelf, :now
             FROM books b WHERE b.id IN ({which})
                 AND b.id NOT IN (SELECT book_id FROM book_shelf_link WHERE shelf = :shelf AND book_id NOT NULL)"
        ),
        false => format!("DELETE FROM book_shelf_link WHERE shelf = :shelf AND book_id IN ({which})"),
    };
    let at = stamp(now());
    let mut args: Vec<(&str, &dyn rusqlite::ToSql)> = vec![(":shelf", &shelf), (":now", &at)];
    args.extend(asked.args.iter().map(|a| (a.0.as_str(), &a.1 as &dyn rusqlite::ToSql)));
    library::rows(db, &sql, me, &args, |_| Ok(()))?;
    touch(db, shelf)
}

pub fn remove(db: &Connection, shelf: i64, book: i64) -> Result<bool> {
    let gone = db.execute("DELETE FROM book_shelf_link WHERE shelf = ? AND book_id = ?", [shelf, book])?;
    touch(db, shelf)?;
    Ok(gone > 0)
}

/// Tells Kobos that something about the shelf is new.
fn touch(db: &Connection, shelf: i64) -> Result<()> {
    db.execute("UPDATE shelf SET last_modified = ? WHERE id = ?", params![stamp(now()), shelf])?;
    Ok(())
}

// ------------------------------------------------------------------ pages

impl Books {
    /// Everything below /shelf.
    pub fn shelf(&self, req: &mut Req, me: &Me, path: &[&str]) -> Result<Res> {
        // Shelves need an owner.
        let member = || if me.user.guest() { Err(Status(403)) } else { Ok(()) };
        match path {
            [] => return self.all_shelves(req, me),
            ["create"] => {
                member()?;
                return self.edit_shelf(req, me, Shelf { owner: me.user.id, ..Shelf::default() });
            }
            [what @ ("add" | "remove"), shelf, book] if req.is_post() => {
                return self.put(req, me, *what == "add", number(shelf)?, number(book)?);
            }
            _ => {}
        }
        let (what, id) = match path {
            [what @ ("edit" | "order" | "delete" | "massadd" | "massremove"), id] => (*what, number(id)?),
            [id, ..] => ("", number(id)?),
            _ => bail!(Status(404)),
        };
        let shelf = get(&*self.db()?, id)?.filter(|s| s.visible(me)).ok_or(Status(404))?;
        if what.is_empty() {
            return self.one_shelf(req, me, &shelf, path);
        }
        if !shelf.editable(me) {
            bail!(Status(403));
        }
        match what {
            "edit" | "order" => self.edit_shelf(req, me, shelf),
            _ if !req.is_post() => bail!(Status(405)),
            "delete" => {
                let db = self.db()?;
                delete(&db, &shelf)?;
                db.commit()?;
                Ok(say("/shelf", &format!("“{}” is gone. Its books are still here.", shelf.name)))
            }
            _ => {
                let kind = req.arg("from").unwrap_or_default();
                let db = self.db()?;
                let asked = Asked::by(&db, req, me, &kind)?;
                mass(&db, me, id, &asked, what == "massadd")?;
                db.commit()?;
                let done = if what == "massadd" { "are now on" } else { "are no longer on" };
                let back = format!("/{kind}/stored?{}", without(&req.query, "from"));
                Ok(say(back, &format!("These books {done} “{}”.", shelf.name)))
            }
        }
    }

    fn all_shelves(&self, req: &Req, me: &Me) -> Result<Res> {
        let db = self.db()?;
        let all = all(&db, me)?;
        let sql = format!(
            "SELECT h.shelf, count(*), b.id, min(h.\"order\") FROM book_shelf_link h
             JOIN books b ON b.id = h.book_id WHERE {} GROUP BY h.shelf",
            me.scope(true)
        );
        let firsts: HashMap<i64, (i64, i64)> =
            library::rows(&db, &sql, me, &[], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
                .into_iter()
                .collect();
        let ids: Vec<i64> = firsts.values().map(|f| f.1).collect();
        let ids = serde_json::json!(ids).to_string();
        let filter = "b.id IN (SELECT value FROM json_each(:ids))";
        let what = What { filter, args: &[(":ids", &ids)], archived: true, ..ALL };
        let books: HashMap<i64, Book> =
            library::list(&db, me, &what, "b.id", -1, 0, false)?.into_iter().map(|b| (b.id, b)).collect();
        let mut out = String::from("<div class=\"head\"><h1>Shelves</h1>");
        if !me.user.guest() {
            out += "<a class=\"button\" href=\"/shelf/create\">New shelf</a>";
        }
        out += "</div>";
        if all.is_empty() {
            out += "<p class=\"empty\">Shelves collect books for a topic, a trip or your Kobo.</p>";
        } else {
            out += "<ul class=\"books\">";
            for s in &all {
                let (count, first) = firsts.get(&s.id).copied().unwrap_or((0, 0));
                let none = Book { title: s.name.clone(), ..Book::default() };
                let front = cover(books.get(&first).unwrap_or(&none), "(max-width: 40rem) 45vw, 11rem", "");
                add!(
                    out,
                    "<li><a href=\"/shelf/{}\">{front}<b>{}</b></a><small>{count} {}{}{}</small></li>",
                    s.id,
                    esc(&s.name),
                    if count == 1 { "book" } else { "books" },
                    if s.public { " · Public" } else { "" },
                    if s.kobo && me.set.kobo && s.owner == me.user.id { " · Kobo" } else { "" }
                );
            }
            out += "</ul>";
        }
        self.page(&db, req, me, "Shelves", "shelf", &out)
    }

    /// /shelf/<id>[/<order>[/<page>]]
    fn one_shelf(&self, req: &Req, me: &Me, shelf: &Shelf, path: &[&str]) -> Result<Res> {
        let order = path.get(1).copied().unwrap_or("stored");
        let page = path.get(2).map_or(Ok(1), |n| number(n))?;
        let sql = match order {
            "shelfnew" => "h.date_added DESC",
            "shelfold" => "h.date_added",
            _ => ORDERS[..8].iter().find(|o| o.0 == order).map_or("h.\"order\"", |o| o.2),
        };
        let db = self.db()?;
        // Links to books that are gone from the library only confuse.
        db.execute(
            "DELETE FROM book_shelf_link WHERE shelf = ? AND book_id NOT IN (SELECT id FROM books)",
            [shelf.id],
        )?;
        db.commit()?;
        let what = What { join: BOOKS, filter: "h.shelf = :x", args: &[(":x", &shelf.id)], archived: true };
        let total = library::count(&db, me, &what)?;
        let per = me.set.per_page;
        let pages = ((total + per - 1) / per).max(1);
        if page < 1 || page > pages {
            bail!(Status(404));
        }
        let mut books = library::list(&db, me, &what, sql, per, (page - 1) * per, false)?;
        library::mark(&db, me, &mut books)?;
        let mut out =
            format!("<div class=\"head\"><h1>{} <span class=\"count\">{total}</span></h1>", esc(&shelf.name));
        if shelf.public {
            out += "<span class=\"tag\">Public</span>";
        }
        if shelf.kobo && me.set.kobo && shelf.owner == me.user.id {
            out += "<span class=\"tag\">On the Kobo</span>";
        }
        if shelf.editable(me) {
            add!(out, "<a class=\"button\" href=\"/shelf/edit/{}\">Edit shelf</a>", shelf.id);
        }
        out += "</div>";
        if books.is_empty() {
            out += "<p class=\"empty\">Nothing here yet. Put books on the shelf from their pages.</p>";
        } else {
            out += &grid(me, &books, &|_| String::new());
        }
        out += &pages::pager(page, pages, &|n| format!("/shelf/{}/{order}/{n}", shelf.id));
        self.page(&db, req, me, &shelf.name, "shelf", &out)
    }

    /// A new shelf, or name, rights, order and books of one there is.
    fn edit_shelf(&self, req: &mut Req, me: &Me, mut shelf: Shelf) -> Result<Res> {
        let new = shelf.id == 0;
        let mut wrong = String::new();
        let mut book = req.arg("book").unwrap_or_default();
        if req.is_post() {
            let form = req.form(4 << 20, &self.cache)?;
            shelf.name = form.get("title").trim().to_string();
            let public = form.has("is_public");
            if public && !me.user.may(people::PUBLIC_SHELVES) {
                bail!(Status(403));
            }
            shelf.public = public;
            if me.set.kobo {
                shelf.kobo = form.has("kobo_sync");
            }
            book = form.get("book").to_string();
            let db = self.db()?;
            if shelf.name.is_empty() {
                wrong = "The shelf needs a name.".into();
            } else if taken(&db, &shelf)? {
                wrong = "There is a shelf of that name already.".into();
            } else {
                if new {
                    shelf = create(&db, me, &shelf.name, public, shelf.kobo)?;
                } else {
                    db.execute(
                        "UPDATE shelf SET name = ?, is_public = ?, kobo_sync = ? WHERE id = ?",
                        params![shelf.name, public, shelf.kobo, shelf.id],
                    )?;
                    let mut places: Vec<(f64, i64)> = vec![];
                    for (name, value) in &form.fields {
                        let id = |prefix: &str| name.strip_prefix(prefix).and_then(|n| n.parse::<i64>().ok());
                        if let Some(book) = id("place_") {
                            places.push((value.trim().parse().unwrap_or(f64::MAX), book));
                        } else if let Some(book) = id("drop_") {
                            remove(&db, shelf.id, book)?;
                        }
                    }
                    places.sort_by(|a, b| a.0.total_cmp(&b.0));
                    let mut stmt = db.prepare_cached(
                        "UPDATE book_shelf_link SET \"order\" = ? WHERE shelf = ? AND book_id = ?",
                    )?;
                    for (n, (_, book)) in places.iter().enumerate() {
                        stmt.execute(params![n as i64 + 1, shelf.id, book])?;
                    }
                    if let Some(by) = ORDERS[..8].iter().find(|o| o.0 == form.get("by")) {
                        arrange(&db, me, shelf.id, by.2)?;
                    }
                    touch(&db, shelf.id)?;
                }
                if shelf.kobo {
                    // It is wanted again.
                    let sql = "DELETE FROM shelf_archive WHERE uuid = ? AND user_id = ?";
                    db.execute(sql, params![shelf.uuid, shelf.owner])?;
                }
                let to = match book.parse::<i64>() {
                    Ok(book) if library::by_id(&db, me, book)?.is_some() => {
                        add(&db, shelf.id, book)?;
                        format!("/book/{book}")
                    }
                    _ => format!("/shelf/{}", shelf.id),
                };
                db.commit()?;
                return Ok(say(to, &format!("“{}” is saved.", shelf.name)));
            }
        }
        let title = if new { "New shelf" } else { "Edit shelf" };
        let mut out = format!("<h1>{title}</h1>");
        if !wrong.is_empty() {
            add!(out, "<p class=\"note bad\" role=\"alert\">{wrong}</p>");
        }
        let on = |on: bool| if on { " checked" } else { "" };
        add!(
            out,
            "<form method=\"post\" class=\"card\"><input type=\"hidden\" name=\"book\" value=\"{}\">\
             <label><span>Name</span><input name=\"title\" value=\"{}\" required maxlength=\"200\"{}></label>",
            esc(&book),
            esc(&shelf.name),
            if new { " autofocus" } else { "" }
        );
        if me.user.may(people::PUBLIC_SHELVES) {
            add!(
                out,
                "<label class=\"check\"><input type=\"checkbox\" name=\"is_public\"{}><span>Everybody can see it</span></label>",
                on(shelf.public)
            );
        }
        if me.set.kobo && shelf.owner == me.user.id {
            add!(
                out,
                "<label class=\"check\"><input type=\"checkbox\" name=\"kobo_sync\"{}><span>Show it on my Kobo</span></label>",
                on(shelf.kobo)
            );
        } else if shelf.kobo {
            out += "<input type=\"hidden\" name=\"kobo_sync\" value=\"on\">";
        }
        let db = self.db()?;
        if !new {
            out += &order_list(&db, me, shelf.id)?;
        }
        add!(
            out,
            "<p class=\"row\"><button class=\"main\">Save</button><a class=\"button plain\" href=\"{}\">Cancel</a></p></form>",
            if new { "/shelf".into() } else { format!("/shelf/{}", shelf.id) }
        );
        if !new {
            let ask = " data-ask=\"Delete this shelf? The books stay.\"";
            out += &button(&format!("/shelf/delete/{}", shelf.id), "danger", ask, "Delete shelf");
        }
        self.page(&db, req, me, title, "shelf", &out)
    }

    /// One book on or off a shelf.
    fn put(&self, req: &Req, me: &Me, wanted: bool, shelf: i64, book: i64) -> Result<Res> {
        // Scripts ask like this; people come from a form.
        let script = req.header("x-requested-with") == Some("XMLHttpRequest");
        let db = self.db()?;
        let on = get(&db, shelf)?.filter(|s| s.visible(me));
        let known = library::by_id(&db, me, book)?.is_some();
        let (Some(on), true) = (on, known || !wanted) else { bail!(Status(if script { 400 } else { 404 })) };
        if !on.editable(me) {
            bail!(Status(403));
        }
        let done = if wanted { add(&db, shelf, book)? } else { remove(&db, shelf, book)? };
        db.commit()?;
        if script {
            return Ok(Res::empty(if done {
                204
            } else if wanted {
                400
            } else {
                410
            }));
        }
        // The buttons are on the book's page.
        Ok(Res::redirect(if known { format!("/book/{book}") } else { format!("/shelf/{shelf}") }))
    }
}

/// Whether another shelf that the same people see has this name.
fn taken(db: &Connection, s: &Shelf) -> Result<bool> {
    let sql = "SELECT 1 FROM shelf WHERE name = ?1 AND id <> ?2 AND is_public = ?3 AND (?3 OR user_id = ?4)";
    Ok(db.prepare_cached(sql)?.exists(params![s.name, s.id, s.public, s.owner])?)
}

/// Brings a shelf into one of the usual orders.
fn arrange(db: &Connection, me: &Me, shelf: i64, order: &str) -> Result<()> {
    let what = What { join: BOOKS, filter: "h.shelf = :x", args: &[(":x", &shelf)], archived: true };
    let books = library::list(db, me, &what, order, -1, 0, false)?;
    let sql = "UPDATE book_shelf_link SET \"order\" = ? WHERE shelf = ? AND book_id = ?";
    let mut stmt = db.prepare_cached(sql)?;
    for (n, b) in books.iter().enumerate() {
        stmt.execute([n as i64 + 1, shelf, b.id])?;
    }
    Ok(())
}

fn order_list(db: &Db, me: &Me, shelf: i64) -> Result<String> {
    let what = What { join: BOOKS, filter: "h.shelf = :x", args: &[(":x", &shelf)], archived: true };
    let books = library::list(db, me, &what, "h.\"order\"", -1, 0, false)?;
    if books.is_empty() {
        return Ok(String::new());
    }
    let mut out = String::from(
        "<label><span>Sort the books</span><select name=\"by\"><option value=\"\">As below</option>",
    );
    for (key, words, _) in &ORDERS[..8] {
        add!(out, "<option value=\"{key}\">{words}</option>");
    }
    out += "</select></label><ol class=\"rows order\">";
    for (n, b) in books.iter().enumerate() {
        let (id, title) = (b.id, esc(&b.title));
        add!(
            out,
            "<li><input type=\"number\" name=\"place_{id}\" value=\"{}\" step=\"any\" aria-label=\"Place of {title}\">\
             <span class=\"grow\"><b class=\"line\">{title}</b> <small>{}</small></span>\
             <label class=\"check\"><input type=\"checkbox\" name=\"drop_{id}\"><span>Remove</span></label></li>",
            n + 1,
            esc(&b.by())
        );
    }
    Ok(out + "</ol>")
}
