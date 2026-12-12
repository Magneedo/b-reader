//! The one SQLite database, the app's folders and the settings table.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

struct State {
    db: Mutex<Connection>,
    data: PathBuf,
    cache: PathBuf,
}

static STATE: OnceLock<State> = OnceLock::new();

const SCHEMA: &str = "
CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE feeds(
    id TEXT PRIMARY KEY, title TEXT NOT NULL, url TEXT NOT NULL, site TEXT NOT NULL,
    category TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE articles(
    id INTEGER PRIMARY KEY, feed TEXT NOT NULL, title TEXT NOT NULL, author TEXT NOT NULL,
    url TEXT NOT NULL, published INTEGER NOT NULL, content TEXT NOT NULL, full TEXT,
    read INTEGER NOT NULL, starred INTEGER NOT NULL);
CREATE INDEX articles_feed ON articles(feed, published);
CREATE INDEX articles_read ON articles(read, published);
-- Read/star changes not yet sent to the server, oldest first.
CREATE TABLE actions(
    seq INTEGER PRIMARY KEY, article INTEGER NOT NULL, tag TEXT NOT NULL, set_ INTEGER NOT NULL);
-- remote: the catalog entry id (NULL for a local file). path: the file, relative to
-- the data folder when inside it (NULL until downloaded).
CREATE TABLE books(
    id INTEGER PRIMARY KEY, remote TEXT UNIQUE, title TEXT NOT NULL, author TEXT NOT NULL,
    description TEXT NOT NULL, series TEXT NOT NULL, links TEXT NOT NULL, cover TEXT NOT NULL,
    path TEXT, added INTEGER NOT NULL, opened INTEGER NOT NULL DEFAULT 0,
    progress REAL NOT NULL DEFAULT 0, position TEXT);
-- Highlights, notes and bookmarks. doc is 'b<book id>' or 'a<article id>'.
CREATE TABLE marks(
    id INTEGER PRIMARY KEY, doc TEXT NOT NULL, kind TEXT NOT NULL, pos TEXT NOT NULL,
    text TEXT NOT NULL, note TEXT NOT NULL, created INTEGER NOT NULL);
CREATE INDEX marks_doc ON marks(doc);
CREATE VIRTUAL TABLE search USING fts5(title, body, doc UNINDEXED, part UNINDEXED);
";

pub fn init(data: &str, cache: &str) -> Result<()> {
    if STATE.get().is_some() {
        return Ok(());
    }
    std::fs::create_dir_all(data)?;
    std::fs::create_dir_all(cache)?;
    let path = Path::new(data).join("breader.sqlite");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        std::fs::set_permissions(data, std::fs::Permissions::from_mode(0o700))?;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    let mut db = Connection::open(path)?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version == 0 {
        db.execute_batch(&format!("BEGIN;{SCHEMA}PRAGMA user_version = 1;COMMIT;"))?;
    }
    if version < 2 {
        db.execute_batch("BEGIN;
            CREATE TABLE search_rows(id INTEGER PRIMARY KEY, title TEXT NOT NULL, body TEXT NOT NULL,
                doc TEXT NOT NULL, part TEXT NOT NULL, UNIQUE(doc, part));
            INSERT OR REPLACE INTO search_rows(title, body, doc, part) SELECT title, body, doc, part FROM search;
            DROP TABLE search;
            CREATE VIRTUAL TABLE search USING fts5(title, body, doc UNINDEXED, part UNINDEXED,
                content='search_rows', content_rowid='id');
            CREATE TRIGGER search_insert AFTER INSERT ON search_rows BEGIN
                INSERT INTO search(rowid,title,body,doc,part) VALUES(new.id,new.title,new.body,new.doc,new.part); END;
            CREATE TRIGGER search_delete AFTER DELETE ON search_rows BEGIN
                INSERT INTO search(search,rowid,title,body,doc,part) VALUES('delete',old.id,old.title,old.body,old.doc,old.part); END;
            CREATE TRIGGER search_update AFTER UPDATE ON search_rows BEGIN
                INSERT INTO search(search,rowid,title,body,doc,part) VALUES('delete',old.id,old.title,old.body,old.doc,old.part);
                INSERT INTO search(rowid,title,body,doc,part) VALUES(new.id,new.title,new.body,new.doc,new.part); END;
            INSERT INTO search(search) VALUES('rebuild');
            CREATE TABLE mark_documents(doc TEXT PRIMARY KEY, title TEXT NOT NULL, author TEXT NOT NULL, url TEXT NOT NULL);
            ALTER TABLE articles ADD COLUMN full_retry INTEGER NOT NULL DEFAULT 0;
            CREATE INDEX actions_article ON actions(article, tag, seq);
            CREATE INDEX articles_published ON articles(published DESC, id DESC);
            PRAGMA user_version=2; COMMIT;")?;
    }
    if version < 3 {
        // Highlights, covers and downloads are keyed by book id, so an id is
        // never handed out twice, not even one an older version deleted.
        let tx = db.transaction()?;
        tx.execute_batch(
            "CREATE TABLE books_v3(
                id INTEGER PRIMARY KEY AUTOINCREMENT, remote TEXT UNIQUE, title TEXT NOT NULL, author TEXT NOT NULL,
                description TEXT NOT NULL, series TEXT NOT NULL, links TEXT NOT NULL, cover TEXT NOT NULL,
                path TEXT, added INTEGER NOT NULL, opened INTEGER NOT NULL DEFAULT 0,
                progress REAL NOT NULL DEFAULT 0, position TEXT);
             INSERT INTO books_v3 SELECT id, remote, title, author, description, series, links, cover,
                path, added, opened, progress, position FROM books;
             DROP TABLE books;
             ALTER TABLE books_v3 RENAME TO books;
             DELETE FROM sqlite_sequence WHERE name = 'books';",
        )?;
        tx.execute(
            "INSERT INTO sqlite_sequence(name, seq) SELECT 'books', max(
                (SELECT coalesce(max(id), 0) FROM books),
                (SELECT coalesce(max(CAST(substr(doc, 2) AS INTEGER)), 0) FROM marks WHERE doc GLOB 'b[0-9]*'),
                (SELECT coalesce(max(CAST(substr(doc, 2) AS INTEGER)), 0) FROM mark_documents WHERE doc GLOB 'b[0-9]*'),
                ?1)",
            [max_file_id(Path::new(data))],
        )?;
        tx.pragma_update(None, "user_version", 3)?;
        tx.commit()?;
    }
    if version < 4 {
        db.execute_batch(
            "BEGIN;
             ALTER TABLE feeds ADD COLUMN icon TEXT NOT NULL DEFAULT '';
             ALTER TABLE books ADD COLUMN finished INTEGER NOT NULL DEFAULT 0;
             PRAGMA user_version = 4; COMMIT;",
        )?;
    }
    db.execute(
        "INSERT OR IGNORE INTO settings VALUES ('export_owner', lower(hex(randomblob(16))))",
        [],
    )?;
    let _ = STATE.set(State {
        db: Mutex::new(db),
        data: data.into(),
        cache: cache.into(),
    });
    Ok(())
}

/// The largest book id named by a cover or download file left on disk.
fn max_file_id(data: &Path) -> i64 {
    ["covers", "books"]
        .iter()
        .filter_map(|dir| std::fs::read_dir(data.join(dir)).ok())
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            name.trim_start_matches('.')
                .split('.')
                .next()?
                .parse::<i64>()
                .ok()
        })
        .max()
        .unwrap_or(0)
}

fn state() -> &'static State {
    STATE.get().expect("init was not called")
}

pub fn db() -> MutexGuard<'static, Connection> {
    state().db.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn data_dir() -> &'static Path {
    &state().data
}

/// A folder under the cache folder, created on demand.
pub fn cache_dir(name: &str) -> Result<PathBuf> {
    let dir = state().cache.join(name);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Stored paths are relative when inside the data folder: iOS moves the
/// app's container between launches.
pub fn to_stored(path: &Path) -> String {
    path.strip_prefix(data_dir())
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

pub fn from_stored(path: &str) -> PathBuf {
    data_dir().join(path)
}

pub fn setting(key: &str) -> Option<String> {
    db().query_row("SELECT value FROM settings WHERE key = ?", [key], |r| {
        r.get(0)
    })
    .optional()
    .ok()
    .flatten()
}

pub fn set_setting(key: &str, value: &str) -> Result<()> {
    db().execute(
        "INSERT OR REPLACE INTO settings VALUES (?, ?)",
        [key, value],
    )?;
    Ok(())
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Replaces what is indexed for one document part.
pub fn index(db: &Connection, doc: &str, part: &str, title: &str, body: &str) -> Result<()> {
    db.prepare_cached(
        "INSERT INTO search_rows(title, body, doc, part) VALUES (?, ?, ?, ?)
         ON CONFLICT(doc, part) DO UPDATE SET title=excluded.title, body=excluded.body
         WHERE title != excluded.title OR body != excluded.body",
    )?
    .execute([title, body, doc, part])?;
    Ok(())
}

/// Turns typed words into an FTS5 query: every word must match, the last as a prefix.
pub fn fts_query(q: &str) -> String {
    let words: Vec<String> = q
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| format!("\"{w}\""))
        .collect();
    if words.is_empty() {
        String::new()
    } else {
        words.join(" ") + "*"
    }
}

/// Articles and books matching `q`, best first.
pub fn search(q: &str) -> Result<Value> {
    let query = fts_query(q);
    if query.is_empty() {
        return Ok(json!([]));
    }
    let db = db();
    let mut stmt = db.prepare(
        "SELECT doc, part, title, snippet(search, 1, '', '', '…', 16)
         FROM search WHERE search MATCH ? ORDER BY bm25(search, 8.0, 1.0) LIMIT 100",
    )?;
    let rows = stmt
        .query_map(params![query], |r| {
            Ok(json!({
                "doc": r.get::<_, String>(0)?, "part": r.get::<_, String>(1)?,
                "title": r.get::<_, String>(2)?, "snippet": r.get::<_, String>(3)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("search")?;
    Ok(json!(rows))
}
