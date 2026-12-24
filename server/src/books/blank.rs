//! What an empty data folder starts with: a library as Calibre keeps it (its
//! format 26) and the users' file as Calibre-Web keeps it, so that both
//! programs can open what is made here.

use std::path::Path;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, params};

use super::people::{self, SWITCHES};
use super::{Settings, uuid4};
use crate::add;
use crate::util;

/// Makes the files that are missing. A users' file without its library is a disk
/// that is not there, and nothing to start over with.
pub fn make(library: &Path, config: &Path) -> Result<()> {
    let (books, users) = (library.join("metadata.db"), config.join("app.db"));
    match (books.exists(), users.exists()) {
        (true, true) => return Ok(()),
        (false, true) => bail!("{} is not there, though {} knows it", books.display(), users.display()),
        _ => {}
    }
    if !books.exists() {
        file(&books, &calibre(), |db| {
            db.execute("INSERT INTO library_id (uuid) VALUES (?)", [uuid4()])?;
            db.execute_batch("PRAGMA user_version = 26")
        })?;
    }
    file(&users, USERS, |db| {
        // Popular, authors, series and so on in the lists of apps, all of them.
        let sees: i64 = SWITCHES.iter().map(|s| s.0).sum();
        db.execute(
            "INSERT INTO settings (config_calibre_dir, config_calibre_web_title, config_books_per_page,
                config_random_books, config_authors_max, config_read_column, config_title_regex, config_uploading,
                config_anonbrowse, config_public_reg, config_kobo_sync, config_kobo_proxy, config_default_role,
                config_default_show, config_default_language, config_upload_formats, config_embed_metadata,
                config_password_policy, config_password_min_length)
             VALUES (?, 'B-Reader', 60, 4, 0, 0, ?, 1, 0, 0, 0, 0, ?, ?, 'all', ?, 1, 1, 8)",
            params![
                std::path::absolute(library).unwrap_or(library.into()).to_string_lossy(),
                Settings::rule("A,An,The,Der,Die,Das,Ein,Eine,Le,La,Les,Un,Une"),
                people::DOWNLOAD | people::VIEW | people::PASSWORD,
                sees,
                "epub,kepub,pdf,cbz,cbt,cbr,cb7,azw,azw3,mobi,prc,lit,fb2,djvu,djv,doc,docx,odt,rtf,html,txt,\
                 mp3,mp4,m4a,m4b,ogg,opus,flac,wav",
            ],
        )?;
        let guest = "INSERT INTO user (name, email, role, password, kindle_mail, locale, sidebar_view, default_language,
                denied_tags, allowed_tags, denied_column_value, allowed_column_value, view_settings, kobo_only_shelves_sync)
             VALUES ('Guest', 'no@email', ?, '', '', 'en', ?, 'all', '', '', '', '', '{}', 0)";
        db.execute(guest, [people::GUEST, sees])?;
        db.execute("INSERT INTO registration (domain, allow) VALUES ('%.%', 1)", []).map(|_| ())
    })
}

/// A new file, whole or not at all.
fn file(path: &Path, tables: &str, fill: impl FnOnce(&Connection) -> rusqlite::Result<()>) -> Result<()> {
    let folder = path.parent().context("odd path")?;
    std::fs::create_dir_all(folder).with_context(|| format!("cannot make {}", folder.display()))?;
    let new = path.with_extension(format!("new-{}", util::hex(&util::random::<4>())));
    let make = || -> Result<()> {
        let db = Connection::open(&new)?;
        db.execute_batch(&format!("BEGIN;{tables}"))?;
        fill(&db)?;
        db.execute_batch("COMMIT")?;
        Ok(())
    };
    make().inspect_err(|_| drop(std::fs::remove_file(&new)))?;
    std::fs::rename(&new, path)?;
    println!("made {}", path.display());
    Ok(())
}

/// What books have several of: table, the column that links to it, what a
/// message calls one, the columns of its own, what a list sorts by.
const LISTS: [(&str, &str, &str, &str, &str); 6] = [
    ("authors", "author", "authors", "name TEXT NOT NULL COLLATE NOCASE, sort TEXT COLLATE NOCASE", "sort"),
    (
        "publishers",
        "publisher",
        "publishers",
        "name TEXT NOT NULL COLLATE NOCASE, sort TEXT COLLATE NOCASE",
        "name",
    ),
    ("ratings", "rating", "", "rating INTEGER CHECK(rating > -1 AND rating < 11)", "rating"),
    (
        "series",
        "series",
        "series",
        "name TEXT NOT NULL COLLATE NOCASE, sort TEXT COLLATE NOCASE",
        "(title_sort(name))",
    ),
    ("tags", "tag", "tags", "name TEXT NOT NULL COLLATE NOCASE", "name"),
    ("languages", "lang_code", "language", "lang_code TEXT NOT NULL COLLATE NOCASE", ""),
];

/// The tables of a Calibre library.
fn calibre() -> String {
    let mut out = String::from(LIBRARY);
    let mut gone = String::new();
    for (table, column, called, own, sort) in LISTS {
        let link = format!("books_{table}_link");
        let name = own.split(' ').next().unwrap_or("");
        let order = if table == "languages" { "item_order INTEGER NOT NULL DEFAULT 0, " } else { "" };
        add!(
            out,
            "CREATE TABLE {table} (id INTEGER PRIMARY KEY, {own}, link TEXT NOT NULL DEFAULT '', UNIQUE ({name}));
             CREATE TABLE {link} (id INTEGER PRIMARY KEY, book INTEGER NOT NULL, {column} INTEGER NOT NULL, {order}UNIQUE(book, {column}));
             CREATE INDEX {link}_aidx ON {link} ({column});
             CREATE INDEX {link}_bidx ON {link} (book);"
        );
        // Links lead from a book there is to a thing there is.
        let book = "WHEN (SELECT id FROM books WHERE id=NEW.book) IS NULL THEN RAISE(ABORT, 'Foreign key violation: book not in books')";
        let thing = format!(
            "WHEN (SELECT id FROM {table} WHERE id=NEW.{column}) IS NULL THEN RAISE(ABORT, 'Foreign key violation: {column} not in {table}')"
        );
        let insert = match table {
            "languages" => "fkc_delete_on_languages_link".into(),
            _ => format!("fkc_insert_{link}"),
        };
        add!(
            out,
            "CREATE TRIGGER {insert} BEFORE INSERT ON {link} BEGIN SELECT CASE {book} {thing} END; END;
             CREATE TRIGGER fkc_update_{link}_a BEFORE UPDATE OF book ON {link} BEGIN SELECT CASE {book} END; END;
             CREATE TRIGGER fkc_update_{link}_b BEFORE UPDATE OF {column} ON {link} BEGIN SELECT CASE {thing} END; END;"
        );
        if !called.is_empty() {
            add!(
                out,
                "CREATE TRIGGER fkc_delete_on_{table} BEFORE DELETE ON {table} BEGIN
                     SELECT CASE WHEN (SELECT COUNT(id) FROM {link} WHERE {column}=OLD.id) > 0
                     THEN RAISE(ABORT, 'Foreign key violation: {called} is still referenced') END; END;"
            );
        }
        add!(gone, "DELETE FROM {link} WHERE book=OLD.id;");
        if !matches!(table, "authors" | "ratings") {
            add!(out, "CREATE INDEX {table}_idx ON {table} ({name} COLLATE NOCASE);");
        }
        // Calibre's own lists: how many books, how good on average.
        for (filtered, all, rated) in
            [("", "", ""), ("filtered_", " AND books_list_filter(book)", " AND books_list_filter(bl.book)")]
        {
            if !sort.is_empty() {
                add!(
                    out,
                    "CREATE VIEW tag_browser_{filtered}{table} AS SELECT id, {name},
                     (SELECT COUNT({link}.id) FROM {link} WHERE {column}={table}.id{all}) count,
                     (SELECT AVG(ratings.rating) FROM {link} AS tl, books_ratings_link AS bl, ratings
                      WHERE tl.{column}={table}.id AND bl.book=tl.book AND ratings.id=bl.rating AND ratings.rating <> 0{rated}) avg_rating,
                     {sort} AS sort FROM {table};"
                );
            }
        }
    }
    // What hangs on one book.
    for (table, name) in
        [("annotations", "annot"), ("comments", "comments"), ("data", "data"), ("last_read_positions", "lrp")]
    {
        for (when, what) in [("insert", "INSERT"), ("update", "UPDATE OF book")] {
            add!(
                out,
                "CREATE TRIGGER fkc_{name}_{when} BEFORE {what} ON {table} BEGIN
                     SELECT CASE WHEN (SELECT id FROM books WHERE id=NEW.book) IS NULL
                     THEN RAISE(ABORT, 'Foreign key violation: book not in books') END; END;"
            );
        }
    }
    for table in [
        "data",
        "last_read_positions",
        "annotations",
        "comments",
        "conversion_options",
        "books_plugin_data",
        "identifiers",
    ] {
        add!(gone, "DELETE FROM {table} WHERE book=OLD.id;");
    }
    add!(out, "CREATE TRIGGER books_delete_trg AFTER DELETE ON books BEGIN {gone} END;");
    for (when, what) in [("insert", "INSERT"), ("update", "UPDATE")] {
        add!(
            out,
            "CREATE TRIGGER series_{when}_trg AFTER {what} ON series BEGIN
                 UPDATE series SET sort=title_sort(NEW.name) WHERE id=NEW.id; END;"
        );
    }
    // Calibre's search in notes.
    let (mut put, mut take) = (String::new(), String::new());
    for (table, words) in [("annotations_fts", ""), ("annotations_fts_stemmed", "porter ")] {
        add!(
            out,
            "CREATE VIRTUAL TABLE {table} USING fts5(searchable_text, content = 'annotations', content_rowid = 'id',
             tokenize = '{words}unicode61 remove_diacritics 2');"
        );
        add!(put, "INSERT INTO {table}(rowid, searchable_text) VALUES (NEW.id, NEW.searchable_text);");
        add!(
            take,
            "INSERT INTO {table}({table}, rowid, searchable_text) VALUES('delete', OLD.id, OLD.searchable_text);"
        );
    }
    for (when, what) in [("insert", put.clone()), ("delete", take.clone()), ("update", take + &put)] {
        add!(out, "CREATE TRIGGER annotations_fts_{when}_trg AFTER {when} ON annotations BEGIN {what} END;");
    }
    out
}

const LIBRARY: &str = "
CREATE TABLE books (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL DEFAULT 'Unknown' COLLATE NOCASE,
    sort TEXT COLLATE NOCASE, timestamp TIMESTAMP DEFAULT CURRENT_TIMESTAMP, pubdate TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
    series_index REAL NOT NULL DEFAULT 1.0, author_sort TEXT COLLATE NOCASE, isbn TEXT DEFAULT '' COLLATE NOCASE,
    lccn TEXT DEFAULT '' COLLATE NOCASE, path TEXT NOT NULL DEFAULT '', flags INTEGER NOT NULL DEFAULT 1, uuid TEXT,
    has_cover BOOL DEFAULT 0, last_modified TIMESTAMP NOT NULL DEFAULT '2000-01-01 00:00:00+00:00');
CREATE TABLE data (id INTEGER PRIMARY KEY, book INTEGER NOT NULL, format TEXT NOT NULL COLLATE NOCASE,
    uncompressed_size INTEGER NOT NULL, name TEXT NOT NULL, UNIQUE(book, format));
CREATE TABLE comments (id INTEGER PRIMARY KEY, book INTEGER NOT NULL, text TEXT NOT NULL COLLATE NOCASE, UNIQUE(book));
CREATE TABLE identifiers (id INTEGER PRIMARY KEY, book INTEGER NOT NULL, type TEXT NOT NULL DEFAULT 'isbn' COLLATE NOCASE,
    val TEXT NOT NULL COLLATE NOCASE, UNIQUE(book, type));
CREATE TABLE custom_columns (id INTEGER PRIMARY KEY AUTOINCREMENT, label TEXT NOT NULL, name TEXT NOT NULL,
    datatype TEXT NOT NULL, mark_for_delete BOOL DEFAULT 0 NOT NULL, editable BOOL DEFAULT 1 NOT NULL,
    display TEXT DEFAULT '{}' NOT NULL, is_multiple BOOL DEFAULT 0 NOT NULL, normalized BOOL NOT NULL, UNIQUE(label));
CREATE TABLE annotations (id INTEGER PRIMARY KEY, book INTEGER NOT NULL, format TEXT NOT NULL COLLATE NOCASE,
    user_type TEXT NOT NULL, user TEXT NOT NULL, timestamp REAL NOT NULL, annot_id TEXT NOT NULL, annot_type TEXT NOT NULL,
    annot_data TEXT NOT NULL, searchable_text TEXT NOT NULL DEFAULT '',
    UNIQUE(book, user_type, user, format, annot_type, annot_id));
CREATE TABLE last_read_positions (id INTEGER PRIMARY KEY, book INTEGER NOT NULL, format TEXT NOT NULL COLLATE NOCASE,
    user TEXT NOT NULL, device TEXT NOT NULL, cfi TEXT NOT NULL, epoch REAL NOT NULL, pos_frac REAL NOT NULL DEFAULT 0,
    UNIQUE(user, device, book, format));
CREATE TABLE conversion_options (id INTEGER PRIMARY KEY, format TEXT NOT NULL COLLATE NOCASE, book INTEGER,
    data BLOB NOT NULL, UNIQUE(format, book));
CREATE TABLE books_plugin_data (id INTEGER PRIMARY KEY, book INTEGER NOT NULL, name TEXT NOT NULL, val TEXT NOT NULL,
    UNIQUE(book, name));
CREATE TABLE annotations_dirtied (id INTEGER PRIMARY KEY, book INTEGER NOT NULL, UNIQUE(book));
CREATE TABLE metadata_dirtied (id INTEGER PRIMARY KEY, book INTEGER NOT NULL, UNIQUE(book));
CREATE TABLE preferences (id INTEGER PRIMARY KEY, key TEXT NOT NULL, val TEXT NOT NULL, UNIQUE(key));
CREATE TABLE library_id (id INTEGER PRIMARY KEY, uuid TEXT NOT NULL, UNIQUE(uuid));
CREATE TABLE feeds (id INTEGER PRIMARY KEY, title TEXT NOT NULL, script TEXT NOT NULL, UNIQUE(title));
CREATE INDEX books_idx ON books (sort COLLATE NOCASE);
CREATE INDEX authors_idx ON books (author_sort COLLATE NOCASE);
CREATE INDEX data_idx ON data (book);
CREATE INDEX formats_idx ON data (format);
CREATE INDEX comments_idx ON comments (book);
CREATE INDEX annot_idx ON annotations (book);
CREATE INDEX lrp_idx ON last_read_positions (book);
CREATE INDEX conversion_options_idx_a ON conversion_options (format COLLATE NOCASE);
CREATE INDEX conversion_options_idx_b ON conversion_options (book);
CREATE INDEX custom_columns_idx ON custom_columns (label);
CREATE TRIGGER books_insert_trg AFTER INSERT ON books BEGIN
    UPDATE books SET sort=title_sort(NEW.title), uuid=uuid4() WHERE id=NEW.id; END;
CREATE TRIGGER books_update_trg AFTER UPDATE ON books BEGIN
    UPDATE books SET sort=title_sort(NEW.title) WHERE id=NEW.id AND OLD.title <> NEW.title; END;
CREATE VIEW meta AS SELECT id, title,
    (SELECT sortconcat(l.id, name) FROM books_authors_link AS l JOIN authors ON (author = authors.id) WHERE book = books.id) authors,
    (SELECT name FROM publishers WHERE publishers.id IN (SELECT publisher FROM books_publishers_link WHERE book=books.id)) publisher,
    (SELECT rating FROM ratings WHERE ratings.id IN (SELECT rating FROM books_ratings_link WHERE book=books.id)) rating,
    timestamp, (SELECT MAX(uncompressed_size) FROM data WHERE book=books.id) size,
    (SELECT concat(name) FROM tags WHERE tags.id IN (SELECT tag FROM books_tags_link WHERE book=books.id)) tags,
    (SELECT text FROM comments WHERE book=books.id) comments,
    (SELECT name FROM series WHERE series.id IN (SELECT series FROM books_series_link WHERE book=books.id)) series,
    series_index, sort, author_sort, (SELECT concat(format) FROM data WHERE data.book=books.id) formats,
    isbn, path, lccn, pubdate, flags, uuid FROM books;";

/// The tables of Calibre-Web that mean something here. It adds what else it
/// wants when it starts, except for `mail_password_e`, which it looks for first,
/// and takes its own defaults for settings that are null.
const USERS: &str = "
CREATE TABLE user (id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT, name VARCHAR(64), email VARCHAR(120), role SMALLINT,
    password VARCHAR, kindle_mail VARCHAR(120), locale VARCHAR(2), sidebar_view INTEGER, default_language VARCHAR(3),
    denied_tags VARCHAR, allowed_tags VARCHAR, denied_column_value VARCHAR, allowed_column_value VARCHAR,
    view_settings JSON, kobo_only_shelves_sync INTEGER, UNIQUE (name), UNIQUE (email));
CREATE TABLE shelf (id INTEGER NOT NULL PRIMARY KEY, uuid VARCHAR, name VARCHAR, is_public INTEGER,
    user_id INTEGER REFERENCES user (id), kobo_sync BOOLEAN, created DATETIME, last_modified DATETIME);
CREATE TABLE book_shelf_link (id INTEGER NOT NULL PRIMARY KEY, book_id INTEGER, \"order\" INTEGER,
    shelf INTEGER REFERENCES shelf (id), date_added DATETIME);
CREATE TABLE shelf_archive (id INTEGER NOT NULL PRIMARY KEY, uuid VARCHAR, user_id INTEGER REFERENCES user (id),
    last_modified DATETIME);
CREATE TABLE book_read_link (id INTEGER NOT NULL PRIMARY KEY, book_id INTEGER, user_id INTEGER REFERENCES user (id),
    read_status INTEGER NOT NULL, last_modified DATETIME, last_time_started_reading DATETIME,
    times_started_reading INTEGER NOT NULL);
CREATE TABLE bookmark (id INTEGER NOT NULL PRIMARY KEY, user_id INTEGER REFERENCES user (id), book_id INTEGER,
    format VARCHAR COLLATE NOCASE, bookmark_key VARCHAR);
CREATE TABLE archived_book (id INTEGER NOT NULL PRIMARY KEY, user_id INTEGER REFERENCES user (id), book_id INTEGER,
    is_archived BOOLEAN, last_modified DATETIME);
CREATE TABLE downloads (id INTEGER NOT NULL PRIMARY KEY, book_id INTEGER, user_id INTEGER REFERENCES user (id));
CREATE TABLE kobo_reading_state (id INTEGER NOT NULL PRIMARY KEY, user_id INTEGER REFERENCES user (id), book_id INTEGER,
    last_modified DATETIME, priority_timestamp DATETIME);
CREATE TABLE kobo_bookmark (id INTEGER NOT NULL PRIMARY KEY,
    kobo_reading_state_id INTEGER REFERENCES kobo_reading_state (id), last_modified DATETIME, location_source VARCHAR,
    location_type VARCHAR, location_value VARCHAR, progress_percent FLOAT, content_source_progress_percent FLOAT);
CREATE TABLE kobo_statistics (id INTEGER NOT NULL PRIMARY KEY,
    kobo_reading_state_id INTEGER REFERENCES kobo_reading_state (id), last_modified DATETIME,
    remaining_time_minutes INTEGER, spent_reading_minutes INTEGER);
CREATE TABLE kobo_synced_books (id INTEGER NOT NULL PRIMARY KEY, user_id INTEGER REFERENCES user (id), book_id INTEGER);
CREATE TABLE remote_auth_token (id INTEGER NOT NULL PRIMARY KEY, auth_token VARCHAR, user_id INTEGER REFERENCES user (id),
    verified BOOLEAN, expiration DATETIME, token_type INTEGER, UNIQUE (auth_token));
CREATE TABLE registration (id INTEGER NOT NULL PRIMARY KEY, domain VARCHAR, allow INTEGER);
CREATE TABLE settings (id INTEGER NOT NULL PRIMARY KEY, mail_password_e VARCHAR, config_calibre_dir VARCHAR, config_calibre_web_title VARCHAR,
    config_books_per_page INTEGER, config_random_books INTEGER, config_authors_max INTEGER, config_read_column INTEGER,
    config_title_regex VARCHAR, config_uploading SMALLINT, config_anonbrowse SMALLINT, config_public_reg SMALLINT,
    config_kobo_sync BOOLEAN, config_kobo_proxy BOOLEAN, config_default_role SMALLINT, config_default_show SMALLINT,
    config_default_language VARCHAR(3), config_columns_to_ignore VARCHAR, config_denied_tags VARCHAR,
    config_allowed_tags VARCHAR, config_restricted_column SMALLINT, config_denied_column_value VARCHAR,
    config_allowed_column_value VARCHAR, config_upload_formats VARCHAR, config_unicode_filename BOOLEAN,
    config_embed_metadata BOOLEAN, config_password_policy BOOLEAN, config_password_min_length INTEGER,
    config_password_number BOOLEAN, config_password_lower BOOLEAN, config_password_upper BOOLEAN,
    config_password_character BOOLEAN, config_password_special BOOLEAN, config_googlebooks_api_key VARCHAR DEFAULT '');";
