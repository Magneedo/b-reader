//! Changes to the library: what it says about a book, its files and its
//! folder. All is written the way Calibre does it, so that Calibre can open the
//! library at any time.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, params};

use super::library::{self, Book, Column, day, plain, stamp};
use super::{Books, Db, Me, languages};
use crate::{clean, util};

/// What to change about a book; None leaves it as it is.
#[derive(Default)]
pub struct Change {
    pub title: Option<String>,
    /// How to sort the title. Empty: as its words say.
    pub sort: Option<String>,
    /// Names as the library keeps them, with "|" for a comma.
    pub authors: Option<Vec<String>>,
    pub author_sort: Option<String>,
    pub series: Option<String>,
    pub index: Option<f64>,
    pub tags: Option<Vec<String>>,
    pub publisher: Option<String>,
    /// Three letters each.
    pub languages: Option<Vec<String>>,
    /// Half stars.
    pub rating: Option<i64>,
    pub published: Option<i64>,
    pub comment: Option<String>,
    pub identifiers: Option<Vec<(String, String)>>,
    pub columns: Vec<(Column, Vec<Value>)>,
}

/// Changes that are made together or not at all: files that were moved go back
/// unless it comes to `finish`.
pub struct Edit<'a> {
    app: &'a Books,
    pub db: Db<'a>,
    moved: Vec<(PathBuf, PathBuf)>,
    /// New folders.
    made: Vec<PathBuf>,
    /// To delete when all is done.
    trash: Vec<PathBuf>,
}

/// A new file next to the library's folders, gone if nobody takes it.
pub struct Staged(PathBuf);

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl Books {
    /// Copies a file into the library's disk, so that it only has to be moved
    /// later on.
    pub fn stage(&self, mut from: impl Read) -> Result<Staged> {
        let staged = Staged(self.library.join(format!(".{}.new", util::token(16))));
        let mut to = File::create_new(&staged.0).context("cannot write to the library")?;
        io::copy(&mut from, &mut to)?;
        to.flush()?;
        Ok(staged)
    }

    pub fn edit(&self) -> Result<Edit<'_>> {
        Ok(Edit { app: self, db: self.db()?, moved: vec![], made: vec![], trash: vec![] })
    }
}

impl Drop for Edit<'_> {
    fn drop(&mut self) {
        for (from, to) in self.moved.drain(..).rev() {
            let _ = from.parent().map(fs::create_dir_all);
            if let Err(e) = fs::rename(&to, &from) {
                eprintln!("<3>cannot move {} back: {e}", to.display());
            }
            let _ = to.parent().map(fs::remove_dir);
        }
        for path in self.made.drain(..).rev() {
            let _ = fs::remove_dir(path);
        }
    }
}

impl Edit<'_> {
    pub fn finish(mut self) -> Result<()> {
        self.db.commit()?;
        self.moved.clear();
        self.made.clear();
        for path in self.trash.drain(..) {
            let gone = if path.is_dir() { fs::remove_dir_all(&path) } else { fs::remove_file(&path) };
            if let Err(e) =
                gone.or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
            {
                eprintln!("<4>cannot delete {}: {e}", path.display());
            }
            // An author without books needs no folder.
            let _ = path.parent().filter(|p| *p != self.app.library).map(fs::remove_dir);
        }
        Ok(())
    }

    pub fn book(&self, id: i64) -> Result<Book> {
        let all = Me::nobody(self.app.settings());
        library::by_id(&self.db, &all, id)?.context("the book is gone")
    }

    /// Changes what the library says about a book; its folder follows. Says
    /// whether anything was different.
    pub fn change(&mut self, id: i64, c: &Change) -> Result<bool> {
        let was = self.book(id)?;
        let (mut any, mut named) = (false, false);
        let set = |column: &str, value: &dyn rusqlite::ToSql| {
            self.db.execute(&format!("UPDATE books SET {column} = ? WHERE id = ?"), params![value, id])
        };

        let title = c.title.as_ref().filter(|t| **t != was.title);
        if let Some(title) = title {
            set("title", title)?;
            named = true;
        }
        let sort = c.sort.as_ref().filter(|s| **s != was.sort);
        if title.is_some() || sort.is_some() {
            let by = sort.filter(|s| !s.is_empty()).cloned();
            let words = || library::title_sort(title.unwrap_or(&was.title), &self.app.settings().articles);
            set("sort", &by.unwrap_or_else(words))?;
            any = true;
        }

        let mut usual = None;
        if let Some(names) = &c.authors {
            for name in names {
                self.respell(name)?;
                let sql = "INSERT OR IGNORE INTO authors (name, sort) VALUES (?, ?)";
                self.db.execute(sql, [name, &library::author_sort(name)])?;
            }
            let all: Vec<Value> = names.iter().map(|n| n.clone().into()).collect();
            if tie(&self.db, &tables("author"), id, &all)? {
                usual = Some(self.sorted(names)?);
                named = true;
            }
        }
        let sort = c.author_sort.as_ref().filter(|s| **s != was.author_sort);
        if usual.is_some() || sort.is_some() {
            let by = match sort.filter(|s| !s.is_empty()) {
                Some(s) => s.clone(),
                None => match usual {
                    Some(u) => u,
                    None => self.sorted(&was.ordered().iter().map(|a| a.name.clone()).collect::<Vec<_>>())?,
                },
            };
            self.db.execute("UPDATE books SET author_sort = ? WHERE id = ?", params![by, id])?;
            any = true;
        }

        let one = |name: &Option<String>| {
            let all: Option<Vec<Value>> = name
                .as_ref()
                .map(|n| Some(n).filter(|n| !n.is_empty()).map(|n| n.clone().into()).into_iter().collect());
            all
        };
        let many = |names: &Option<Vec<String>>| {
            let all: Option<Vec<Value>> =
                names.as_ref().map(|n| n.iter().map(|n| n.clone().into()).collect());
            all
        };
        let rating = c.rating.map(|r| if r > 0 { vec![Value::Integer(r.min(10))] } else { vec![] });
        for (key, values) in [
            ("series", one(&c.series)),
            ("publisher", one(&c.publisher)),
            ("category", many(&c.tags)),
            ("language", many(&c.languages)),
            ("ratings", rating),
        ] {
            if let Some(values) = values {
                any |= tie(&self.db, &tables(key), id, &values)?;
            }
        }
        let set = |column: &str, value: &dyn rusqlite::ToSql| {
            self.db.execute(&format!("UPDATE books SET {column} = ? WHERE id = ?"), params![value, id])
        };
        if let Some(index) = c.index.filter(|i| *i != was.index) {
            set("series_index", &index)?;
            any = true;
        }
        if let Some(at) = c.published.filter(|at| day(*at) != day(was.published)) {
            set("pubdate", &stamp(at))?;
            any = true;
        }
        if let Some(text) = c.comment.as_ref().filter(|t| **t != was.comment.unwrap_or_default()) {
            self.db.execute("DELETE FROM comments WHERE book = ?", [id])?;
            if !text.is_empty() {
                self.db.execute("INSERT INTO comments (book, text) VALUES (?, ?)", params![id, text])?;
            }
            any = true;
        }
        if let Some(new) = &c.identifiers {
            let (mut a, mut b) = (new.clone(), was.identifiers.clone());
            a.sort();
            b.sort();
            if a != b {
                self.db.execute("DELETE FROM identifiers WHERE book = ?", [id])?;
                for (kind, value) in new {
                    let sql = "INSERT OR REPLACE INTO identifiers (book, type, val) VALUES (?, ?, ?)";
                    self.db.execute(sql, params![id, kind, value])?;
                }
                any = true;
            }
        }
        for (column, values) in &c.columns {
            any |= fill(&self.db, column, id, values)?;
        }

        if any || named {
            self.touch(id)?;
        }
        if named {
            self.relocate(id)?;
            self.forget(id)?;
        }
        Ok(any || named)
    }

    /// "Austen, Jane & Twain, Mark"
    fn sorted(&self, names: &[String]) -> Result<String> {
        let mut sorts = vec![];
        for name in names {
            let sql = "SELECT sort FROM authors WHERE name = ?";
            let known: Option<Option<String>> = self.db.query_row(sql, [name], |r| r.get(0)).optional()?;
            sorts.push(
                known.flatten().filter(|s| !s.is_empty()).unwrap_or_else(|| library::author_sort(name)),
            );
        }
        Ok(sorts.join(" & "))
    }

    /// An author whose name only gets other capitals stays the same author, in
    /// all books.
    fn respell(&mut self, name: &str) -> Result<()> {
        let found = alike(&self.db, "authors", "name", &name.to_string().into())?;
        let Some((id, _)) = found.filter(|f| f.1 != Value::Text(name.into())) else { return Ok(()) };
        let old: Option<String> =
            self.db.query_row("SELECT sort FROM authors WHERE id = ?", [id], |r| r.get(0))?;
        let new = library::author_sort(name);
        self.db.execute("UPDATE authors SET name = ?, sort = ? WHERE id = ?", params![name, new, id])?;
        for book in books(&self.db, "SELECT book FROM books_authors_link WHERE author = ?", id)? {
            let sql = "UPDATE books SET author_sort = replace(author_sort, ?, ?) WHERE id = ?";
            self.db.execute(sql, params![old.as_deref().unwrap_or(""), new, book])?;
            self.touch(book)?;
            self.relocate(book)?;
        }
        Ok(())
    }

    /// Notes that a book is not what it was, for Kobos and for Calibre, which
    /// then writes its own copy of the details.
    fn touch(&self, id: i64) -> Result<()> {
        self.db
            .execute("UPDATE books SET last_modified = ? WHERE id = ?", params![stamp(library::now()), id])?;
        self.db.execute("INSERT OR IGNORE INTO metadata_dirtied (book) VALUES (?)", [id])?;
        Ok(())
    }

    /// Kobos get the book anew.
    fn forget(&self, id: i64) -> Result<()> {
        self.db.execute("DELETE FROM kobo_synced_books WHERE book_id = ?", [id])?;
        Ok(())
    }

    fn place(&self, relative: &str) -> Result<PathBuf> {
        self.app.place(relative).with_context(|| format!("odd path in the library: {relative}"))
    }

    /// Moves a file or folder; one that is in the way goes when all is done.
    fn shift(&mut self, from: PathBuf, to: PathBuf) -> Result<()> {
        if to.exists() {
            let away = to.with_file_name(format!(".{}.old", util::token(16)));
            fs::rename(&to, &away)?;
            self.trash.push(away.clone());
            self.moved.push((to.clone(), away));
        }
        fs::rename(&from, &to).with_context(|| format!("cannot move {}", from.display()))?;
        self.moved.push((from, to));
        Ok(())
    }

    /// Gives a book's folder and files the names that fit title and author.
    fn relocate(&mut self, id: i64) -> Result<()> {
        let b = self.book(id)?;
        let author = b.ordered().first().map_or("Unknown".into(), |a| a.name.clone());
        let folder = format!("{}/{} ({id})", self.safe(&author, 96), self.safe(&b.title, 96));
        if folder == b.path {
            return Ok(());
        }
        let new = self.place(&folder)?;
        let parent = new.parent().context("odd path")?.to_path_buf();
        for path in [&parent, &new] {
            if !path.exists() && (*path == parent || b.path.is_empty()) {
                fs::create_dir(path).with_context(|| format!("cannot make {}", path.display()))?;
                self.made.push(path.clone());
            }
        }
        if !b.path.is_empty() {
            let old = self.place(&b.path)?;
            if !old.is_dir() {
                anyhow::bail!("the folder “{}” is missing", b.path);
            }
            match new.exists() {
                false => self.shift(old.clone(), new.clone())?,
                // Something was left there: the files go in between.
                true => {
                    for entry in fs::read_dir(&old)? {
                        let entry = entry?;
                        self.shift(entry.path(), new.join(entry.file_name()))?;
                    }
                    self.trash.push(old.clone());
                }
            }
            let _ = old.parent().map(fs::remove_dir);
        }
        self.db.execute("UPDATE books SET path = ? WHERE id = ?", params![folder, id])?;
        let name = self.file_name(&b);
        for f in b.formats.iter().filter(|f| f.name != name) {
            let ending = f.kind.to_lowercase();
            let from = new.join(format!("{}.{ending}", f.name));
            // What is missing cannot be renamed; its entry stays as it is.
            if from.is_file() {
                self.shift(from, new.join(format!("{name}.{ending}")))?;
                let sql = "UPDATE data SET name = ? WHERE book = ? AND format = ?";
                self.db.execute(sql, params![name, id, f.kind])?;
            }
        }
        Ok(())
    }

    /// "Title - Author", what a book's files are called.
    fn file_name(&self, b: &Book) -> String {
        let author = b.ordered().first().map_or("Unknown".into(), |a| a.name.clone());
        format!("{} - {}", self.safe(&b.title, 42), self.safe(&author, 42))
    }

    fn safe(&self, text: &str, most: usize) -> String {
        match self.app.settings().plain_files {
            true => safe(&library::ascii(text), most),
            false => safe(text, most),
        }
    }

    // -------------------------------------------------------- books and files

    /// A new book without files. Gives its number.
    pub fn add(&mut self, c: &Change) -> Result<i64> {
        let now = stamp(library::now());
        self.db.execute(
            "INSERT INTO books (title, author_sort, timestamp, pubdate, series_index, last_modified, path)
             VALUES ('', '', ?1, ?2, 1.0, ?1, '')",
            params![now, stamp(library::UNDATED)],
        )?;
        let id = self.db.last_insert_rowid();
        self.change(id, c)?;
        Ok(id)
    }

    /// Puts a file into a book's folder, in place of one of the same kind.
    pub fn put(&mut self, id: i64, file: &Path, kind: &str) -> Result<()> {
        let (b, kind) = (self.book(id)?, kind.to_uppercase());
        let name = b.format(&kind).map_or_else(|| self.file_name(&b), |f| f.name.clone());
        let to = self.place(&format!("{}/{name}.{}", b.path, kind.to_lowercase()))?;
        let size = fs::metadata(file)?.len() as i64;
        self.shift(file.to_path_buf(), to)?;
        self.db.execute(
            "INSERT INTO data (book, format, uncompressed_size, name) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (book, format) DO UPDATE SET uncompressed_size = ?3",
            params![id, kind, size, name],
        )?;
        self.changed_file(id, &kind)
    }

    /// Takes a staged file in.
    pub fn take(&mut self, id: i64, file: &Staged, kind: &str) -> Result<()> {
        self.put(id, &file.0, kind)
    }

    /// Takes a file out of the library.
    pub fn drop_file(&mut self, id: i64, kind: &str) -> Result<()> {
        let b = self.book(id)?;
        let f = b.format(kind).ok_or(crate::http::Status(404))?;
        self.trash.push(self.place(&format!("{}/{}.{}", b.path, f.name, f.kind.to_lowercase()))?);
        self.db.execute("DELETE FROM data WHERE book = ? AND format = ?", params![id, f.kind])?;
        self.changed_file(id, &f.kind)
    }

    fn changed_file(&self, id: i64, kind: &str) -> Result<()> {
        self.touch(id)?;
        if matches!(kind, "EPUB" | "KEPUB") { self.forget(id) } else { Ok(()) }
    }

    /// A new cover, or none.
    pub fn cover(&mut self, id: i64, file: Option<&Staged>) -> Result<()> {
        let to = self.place(&format!("{}/cover.jpg", self.book(id)?.path))?;
        match file {
            Some(f) => self.shift(f.0.clone(), to)?,
            None => self.trash.push(to),
        }
        self.db.execute("UPDATE books SET has_cover = ? WHERE id = ?", params![file.is_some(), id])?;
        self.touch(id)
    }

    /// Deletes a book with all its files.
    pub fn delete(&mut self, id: i64) -> Result<()> {
        let b = self.book(id)?;
        // Only a folder of the usual kind: "Author/Title (7)".
        if b.path.matches('/').count() == 1 {
            self.trash.push(self.place(&b.path)?);
        } else {
            eprintln!("<4>the files of book {id} stay: odd folder");
        }
        for key in ["author", "series", "category", "publisher", "language", "ratings"] {
            tie(&self.db, &tables(key), id, &[])?;
        }
        let mut stmt =
            self.db.prepare("SELECT id, normalized FROM custom_columns WHERE datatype <> 'composite'")?;
        let columns: Vec<(i64, bool)> =
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        for (n, linked) in columns {
            empty(&self.db, n, linked, id)?;
        }
        // Calibre's own trigger takes the rest of the library's tables along.
        self.db.execute("DELETE FROM books WHERE id = ?", [id])?;
        self.db.execute("DELETE FROM metadata_dirtied WHERE book = ?", [id])?;
        for table in ["book_shelf_link", "book_read_link", "downloads"] {
            self.db.execute(&format!("DELETE FROM main.{table} WHERE book_id = ?"), [id])?;
        }
        Ok(())
    }

    /// Gives a book the files that only the others have, and deletes those.
    pub fn merge(&mut self, id: i64, others: &[i64]) -> Result<()> {
        for other in others.iter().filter(|o| **o != id) {
            for f in self.book(*other)?.formats {
                let b = self.book(*other)?;
                let from = self.place(&format!("{}/{}.{}", b.path, f.name, f.kind.to_lowercase()))?;
                if self.book(id)?.format(&f.kind).is_none() && from.is_file() {
                    self.put(id, &from, &f.kind)?;
                }
            }
            self.delete(*other)?;
        }
        Ok(())
    }
}

fn books(db: &Connection, sql: &str, id: i64) -> Result<Vec<i64>> {
    Ok(db.prepare(sql)?.query_map([id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
}

// ------------------------------------------------- names shared by many books

/// Names in a table of their own and the table that ties them to books.
struct Tables {
    names: String,
    name: &'static str,
    link: String,
    to: &'static str,
}

fn tables(key: &str) -> Tables {
    let (names, name, link, to) = match key {
        "author" => ("authors", "name", "books_authors_link", "author"),
        "series" => ("series", "name", "books_series_link", "series"),
        "category" => ("tags", "name", "books_tags_link", "tag"),
        "publisher" => ("publishers", "name", "books_publishers_link", "publisher"),
        "language" => ("languages", "lang_code", "books_languages_link", "lang_code"),
        _ => ("ratings", "rating", "books_ratings_link", "rating"),
    };
    Tables { names: names.into(), name, link: link.into(), to }
}

fn own_tables(column: i64) -> Tables {
    let (names, link) = (format!("custom_column_{column}"), format!("books_custom_column_{column}_link"));
    Tables { names, name: "value", link, to: "value" }
}

/// The entry with this name, or else one that differs only in capitals.
fn alike(db: &Connection, names: &str, name: &str, value: &Value) -> Result<Option<(i64, Value)>> {
    let row = |r: &rusqlite::Row| Ok((r.get(0)?, r.get(1)?));
    let sql = format!("SELECT id, {name} FROM {names} WHERE {name} = ? COLLATE BINARY");
    let same = db.prepare_cached(&sql)?.query_row([value], row).optional()?;
    let (None, Value::Text(text)) = (&same, value) else { return Ok(same) };
    let small = text.to_lowercase();
    let mut stmt = db.prepare_cached(&format!("SELECT id, {name} FROM {names} WHERE plain({name}) = ?"))?;
    let all = stmt.query_map([plain(text)], row)?.collect::<rusqlite::Result<Vec<(i64, Value)>>>()?;
    Ok(all.into_iter().find(|f| matches!(&f.1, Value::Text(t) if t.to_lowercase() == small)))
}

/// Ties a book to exactly these names, in this order. New ones are added, and
/// those that no book has any more go.
fn tie(db: &Connection, t: &Tables, book: i64, new: &[Value]) -> Result<bool> {
    let Tables { names, name, link, to } = t;
    let sql = format!(
        "SELECT x.id, x.{name} FROM {link} l JOIN {names} x ON x.id = l.{to} WHERE l.book = ? ORDER BY l.id"
    );
    let now: Vec<(i64, Value)> = db
        .prepare_cached(&sql)?
        .query_map([book], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    if now.iter().map(|n| &n.1).eq(new) {
        return Ok(false);
    }
    let mut ids = vec![];
    for value in new {
        let id = match alike(db, names, name, value)? {
            Some((id, known)) => {
                if known != *value {
                    db.execute(&format!("UPDATE {names} SET {name} = ? WHERE id = ?"), params![value, id])?;
                    db.execute(
                        &format!(
                            "INSERT OR IGNORE INTO metadata_dirtied (book) SELECT book FROM {link} WHERE {to} = ?"
                        ),
                        [id],
                    )?;
                }
                id
            }
            None => {
                db.execute(&format!("INSERT INTO {names} ({name}) VALUES (?)"), [value])?;
                db.last_insert_rowid()
            }
        };
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    db.execute(&format!("DELETE FROM {link} WHERE book = ?"), [book])?;
    for id in &ids {
        db.execute(&format!("INSERT INTO {link} (book, {to}) VALUES (?, ?)"), [book, *id])?;
    }
    if link == "books_languages_link" {
        let sql = "UPDATE books_languages_link SET item_order = (SELECT count(*) FROM books_languages_link o
                   WHERE o.book = ?1 AND o.id < books_languages_link.id) WHERE book = ?1";
        db.execute(sql, [book])?;
    }
    for (id, _) in now.iter().filter(|n| !ids.contains(&n.0)) {
        let sql = format!("DELETE FROM {names} WHERE id = ?1 AND id NOT IN (SELECT {to} FROM {link})");
        db.execute(&sql, [id])?;
    }
    Ok(true)
}

/// The values of a book in one of the owner's columns.
fn fill(db: &Connection, c: &Column, book: i64, new: &[Value]) -> Result<bool> {
    if c.linked {
        return tie(db, &own_tables(c.id), book, new);
    }
    let table = format!("custom_column_{}", c.id);
    let sql = format!("SELECT value FROM {table} WHERE book = ?");
    let now: Option<Value> = db.query_row(&sql, [book], |r| r.get(0)).optional()?;
    // 3 and 3.0 are the same price; a date's time of day is not shown.
    let same = |a: &Value, b: &Value| match (a, b) {
        (Value::Integer(a), Value::Real(b)) | (Value::Real(b), Value::Integer(a)) => *a as f64 == *b,
        (Value::Text(a), Value::Text(b)) if c.kind == "datetime" => {
            day(library::moment(a)) == day(library::moment(b))
        }
        _ => a == b,
    };
    match (&now, new.first()) {
        (None, None) => return Ok(false),
        (Some(a), Some(b)) if same(a, b) => return Ok(false),
        _ => {}
    }
    empty(db, c.id, false, book)?;
    if let Some(value) = new.first() {
        db.execute(&format!("INSERT INTO {table} (book, value) VALUES (?, ?)"), params![book, value])?;
    }
    Ok(true)
}

fn empty(db: &Connection, column: i64, linked: bool, book: i64) -> Result<()> {
    match linked {
        true => tie(db, &own_tables(column), book, &[])? as usize,
        false => db.execute(&format!("DELETE FROM custom_column_{column} WHERE book = ?"), [book])?,
    };
    Ok(())
}

// ------------------------------------------------------- names of files

/// A name for a file or folder of at most `most` bytes, by the rules the library
/// was filled with so far.
fn safe(text: &str, most: usize) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut rest, mut dot) = (text, false);
    if let Some(short) = text.strip_suffix('.') {
        (rest, dot) = (short, true);
    }
    let mut last = ' ';
    for c in rest.chars().filter(|c| *c != '\0') {
        match c {
            '/' | ':' => out.push('_'),
            '*' | '+' | '\\' | '"' | '<' | '>' | '?' => {
                if !matches!(last, '*' | '+' | '\\' | '"' | '<' | '>' | '?') {
                    out.push('_');
                }
            }
            '|' if last == '|' => {}
            '|' => out.push(','),
            c => out.push(c),
        }
        last = c;
    }
    if dot {
        out.push('_');
    }
    let cut = out[..out.floor_char_boundary(most)].trim();
    if cut.is_empty() { "_".into() } else { cut.into() }
}

// ---------------------------------------------------------- what people type

/// One line without anything that cannot be seen.
pub fn line(text: &str) -> String {
    let text: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    util::squeeze(&text)
}

/// Parts of a list, each once, whatever its capitals.
pub fn parts(text: &str, mark: char) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for part in text.split(mark).map(line).filter(|p| !p.is_empty()) {
        if !out.iter().any(|o| o.to_lowercase() == part.to_lowercase()) {
            out.push(part);
        }
    }
    out
}

/// "Jane Austen & Verne, Jules"; nobody is "Unknown".
pub fn authors(text: &str) -> Vec<String> {
    let all: Vec<String> = parts(text, '&').into_iter().map(|a| a.replace(',', "|")).collect();
    if all.is_empty() { vec!["Unknown".into()] } else { all }
}

/// Whether a text has tags in it, or is just text.
pub fn tagged(html: &str) -> bool {
    let tag = |t: &str| t.starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '/' | '!'));
    html.split('<').skip(1).any(tag)
}

/// A description as the library may keep it: nothing in it runs or loads.
pub fn description(html: &str) -> String {
    let html: String =
        html.replace("\r\n", "\n").chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect();
    if !tagged(&html) {
        return html.trim().into();
    }
    let link = |to: &str| clean::harmless(to).then(|| to.to_string());
    let rules = clean::Rules { link: &link, media: &|_| None, style: false, frames: false };
    let out = clean::clean(&html, &rules);
    if clean::words(&out).is_empty() { String::new() } else { out.trim().into() }
}

/// "3", "2.5" and "2,5".
pub fn index(text: &str) -> Option<f64> {
    let n: f64 = text.trim().replace(',', ".").parse().ok()?;
    (n.is_finite() && (0.0..1e6).contains(&n)).then_some(n)
}

impl Change {
    /// From the fields of a form. What is missing there stays as it is; what
    /// makes no sense comes back in words.
    pub fn read(get: &dyn Fn(&str) -> Option<String>, columns: &[Column]) -> Result<Change, String> {
        let mut c = Change::default();
        let title = |t: String| if t.is_empty() { "Unknown".to_string() } else { t };
        let text = |name: &str| get(name).map(|t| line(&t));
        c.title = text("title").map(title);
        c.sort = text("sort");
        c.authors = get("authors").map(|t| authors(&t));
        c.author_sort = text("author_sort");
        c.series = text("series");
        if let Some(t) = text("series_index").filter(|t| !t.is_empty()) {
            c.index = Some(index(&t).ok_or_else(|| format!("“{t}” is no number for a series."))?);
        }
        c.tags = get("tags").map(|t| parts(&t, ','));
        c.publisher = text("publisher");
        if let Some(t) = get("languages") {
            let mut all: Vec<String> = vec![];
            for name in parts(&t, ',') {
                let code =
                    languages::code(&name).ok_or_else(|| format!("“{name}” is no language known here."))?;
                if !all.iter().any(|a| a == code) {
                    all.push(code.into());
                }
            }
            c.languages = Some(all);
        }
        c.rating = text("rating").map(|t| t.parse().unwrap_or(0).clamp(0, 10));
        c.published = text("pubdate").map(|t| date(&t, library::UNDATED)).transpose()?;
        c.comment = get("comments").map(|t| description(&t));
        if let Some(t) = get("identifiers") {
            let mut all: Vec<(String, String)> = vec![];
            for l in t.lines().map(line).filter(|l| !l.is_empty()) {
                let bare = l.chars().all(|c| c.is_ascii_digit() || matches!(c, '-' | ' ' | 'X' | 'x'));
                let (kind, value) = match l.split_once(':') {
                    Some((kind, value)) => (kind.trim().to_lowercase(), value.trim().to_string()),
                    None if bare => ("isbn".into(), l.clone()),
                    None => return Err(format!("“{l}” needs a kind, like isbn: {l}")),
                };
                if kind.is_empty() || value.is_empty() || kind.contains([',', '|']) {
                    return Err(format!("“{l}” is no number with a kind, like isbn: 9780141439600"));
                }
                all.retain(|a| a.0 != kind);
                all.push((kind, value));
            }
            c.identifiers = Some(all);
        }
        for column in columns {
            let Some(t) = get(&format!("custom_column_{}", column.id)) else { continue };
            c.columns.push((column.clone(), value(column, &t)?));
        }
        Ok(c)
    }
}

/// "2024-02-29" as a moment; nothing is `none`.
fn date(text: &str, none: i64) -> Result<i64, String> {
    if text.is_empty() {
        return Ok(none);
    }
    match library::moment(text) {
        library::NEVER => Err(format!("“{text}” is no date like 2024-02-29.")),
        at => Ok(at),
    }
}

/// What was typed for one of the owner's columns.
fn value(c: &Column, text: &str) -> Result<Vec<Value>, String> {
    let short = line(text);
    if short.is_empty() {
        return Ok(vec![]);
    }
    let wrong = || format!("“{short}” does not fit “{}”.", c.name);
    let number = || short.replace(',', ".").parse::<f64>().ok().filter(|n| n.is_finite());
    let one = match c.kind.as_str() {
        "bool" => match short.as_str() {
            "1" => Value::Integer(1),
            "0" => Value::Integer(0),
            _ => return Err(wrong()),
        },
        "int" => {
            Value::Integer(number().filter(|n| n.fract() == 0.0 && n.abs() < 1e15).ok_or_else(wrong)? as i64)
        }
        "float" => Value::Real(number().ok_or_else(wrong)?),
        "rating" => match short.parse::<i64>().map_err(|_| wrong())? {
            0 => return Ok(vec![]),
            n => Value::Integer(n.clamp(0, 10)),
        },
        "datetime" => Value::Text(stamp(date(&short, 0)?)),
        "comments" => Value::Text(description(text)),
        "enumeration" if !c.choices().contains(&short.as_str()) => return Err(wrong()),
        _ if c.multiple => return Ok(parts(text, ',').into_iter().map(Value::Text).collect()),
        _ => Value::Text(short),
    };
    Ok(vec![one])
}

/// The other way round: a book's details as the fields of a form.
pub fn fields(b: &Book, columns: &[(Column, Vec<Value>)]) -> Vec<(String, String)> {
    let names = |all: &[library::Named]| all.iter().map(|n| n.name.clone()).collect::<Vec<_>>().join(", ");
    let mut out: Vec<(String, String)> = [
        ("title", b.title.clone()),
        ("sort", b.sort.clone()),
        ("authors", b.by()),
        ("author_sort", b.author_sort.clone()),
        ("series", b.series.as_ref().map_or(String::new(), |s| s.name.clone())),
        ("series_index", library::float(b.index)),
        ("tags", names(&b.tags)),
        ("publisher", b.publishers.first().map_or(String::new(), |p| p.name.clone())),
        ("languages", b.languages.iter().map(|l| languages::name(l)).collect::<Vec<_>>().join(", ")),
        ("rating", b.rating.unwrap_or(0).to_string()),
        ("pubdate", day(b.published)),
        ("comments", b.comment.clone().unwrap_or_default()),
        (
            "identifiers",
            b.identifiers.iter().map(|i| format!("{}: {}", i.0, i.1)).collect::<Vec<_>>().join("\n"),
        ),
    ]
    .map(|(name, value)| (name.to_string(), value))
    .into();
    for (c, values) in columns {
        let all: Vec<String> = values
            .iter()
            .map(|v| match (c.kind.as_str(), v) {
                ("datetime", Value::Text(t)) => day(library::moment(t)),
                ("rating" | "bool", Value::Integer(n)) => n.to_string(),
                _ => library::written(c, v),
            })
            .collect();
        out.push((format!("custom_column_{}", c.id), all.join(", ")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names() {
        assert_eq!(safe("What? Why: a/b.", 96), "What_ Why_ a_b_");
        assert_eq!(safe("a?*\"b||c", 96), "a_b,c");
        assert_eq!(safe("..", 96), "._");
        assert_eq!(safe("../../x", 96), ".._.._x");
        assert_eq!((safe(".", 9), safe(" ", 9), safe("ä\0ä", 3)), ("_".into(), "_".into(), "ä".into()));
    }

    #[test]
    fn what_people_type() {
        assert_eq!(authors("Jane  Austen& King, Jr. & jane austen &"), ["Jane Austen", "King| Jr."]);
        assert_eq!(
            (authors(" & "), parts("a, B,b,,ä,Ä", ',')),
            (vec!["Unknown".to_string()], vec!["a".into(), "B".into(), "ä".into()])
        );
        assert_eq!((index("2,5"), index("-1"), index("nan"), index("1e9")), (Some(2.5), None, None, None));
        let read = |name: &'static str, value: &'static str| {
            Change::read(&move |n: &str| (n == name).then(|| value.to_string()), &[])
        };
        let ids =
            read("identifiers", "ISBN: 978-1\n\n978-2\r\nuri: http://a/b:c").unwrap().identifiers.unwrap();
        assert_eq!(ids, [("isbn".into(), "978-2".into()), ("uri".into(), "http://a/b:c".into())]);
        assert!(read("identifiers", "what").is_err() && read("languages", "English, Klingonish").is_err());
        assert!(read("pubdate", "tomorrow").is_err() && read("series_index", "x").is_err());
        assert_eq!(read("pubdate", "").unwrap().published, Some(library::UNDATED));
        let c = read("title", " \t").unwrap();
        assert_eq!((c.title.as_deref(), c.sort, c.tags), (Some("Unknown"), None, None));
        assert_eq!(description("<p onclick=x>a</p><script>b</script>"), "<p>a</p>");
        assert_eq!(description(" a < b\r\n\r\nc "), "a < b\n\nc");
    }
}
