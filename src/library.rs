//! The library: books from the catalog and local files, opening them in the
//! right engine, reading positions, and highlights, notes and bookmarks.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::db::{self, db};
use crate::{book, comic, net, pages};

fn is_comic(path: &Path) -> bool {
    path.is_dir()
        || matches!(
            book::extension(path).as_str(),
            "cbz" | "cbr" | "cb7" | "cbt" | "zip" | "rar" | "7z" | "tar"
        )
}

pub(crate) fn cover_path(id: i64) -> Result<PathBuf> {
    let dir = db::data_dir().join("covers");
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join(id.to_string()))
}

pub fn books(a: &Value) -> Result<Value> {
    let mut filter = String::from("1");
    let mut values = vec![];
    match a["show"].as_str() {
        Some("downloaded") => filter += " AND path IS NOT NULL",
        Some("reading") => filter += " AND opened > 0 AND progress < 0.99 AND NOT finished",
        Some("finished") => filter += " AND finished",
        _ => {}
    }
    let query = db::fts_query(a["q"].as_str().unwrap_or(""));
    if !query.is_empty() {
        filter += " AND id IN (SELECT CAST(substr(doc, 2) AS INTEGER) FROM search WHERE search MATCH ? AND doc LIKE 'b%')";
        values.push(query);
    }
    // Calibre-Web names a series "Name [2]": by name, then by number.
    let series =
        "series = '', rtrim(substr(series, 1, instr(series || ' [', ' [') - 1)) COLLATE NOCASE,
        CAST(substr(series, instr(series, ' [') + 2) AS REAL), title COLLATE NOCASE";
    let order = match a["sort"].as_str() {
        Some("title") => "title COLLATE NOCASE".to_string(),
        Some("author") => format!("author COLLATE NOCASE, {series}"),
        Some("series") => series.to_string(),
        _ => "opened DESC, added DESC, id DESC".to_string(),
    };
    let db = db();
    let mut stmt = db.prepare(&format!(
        "SELECT id, title, author, series, description, path, remote IS NOT NULL, progress, opened, finished FROM books WHERE {filter} ORDER BY {order}"
    ))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(values), |r| {
            let path: Option<String> = r.get(5)?;
            Ok(json!({
                "id": r.get::<_, i64>(0)?, "title": r.get::<_, String>(1)?, "author": r.get::<_, String>(2)?,
                "series": r.get::<_, String>(3)?, "description": r.get::<_, String>(4)?,
                "format": path.as_deref().map(|p| book::extension(Path::new(p))), "downloaded": path.is_some(),
                "remote": r.get::<_, bool>(6)?, "progress": r.get::<_, f64>(7)?, "opened": r.get::<_, i64>(8)?,
                "finished": r.get::<_, bool>(9)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!(rows))
}

/// Adds a local file (or a folder of pictures) to the library.
pub fn import(path: &str) -> Result<Value> {
    let path = Path::new(path);
    let stored = db::to_stored(path);
    if let Some(id) = db()
        .query_row("SELECT id FROM books WHERE path = ?", [&stored], |r| {
            r.get::<_, i64>(0)
        })
        .optional()?
    {
        return Ok(json!({ "id": id }));
    }
    let extension = book::extension(path);
    let (title, author, description, cover) = if is_comic(path) {
        let (title, author, cover) = comic::describe(path)?;
        (title, author, String::new(), Some(cover))
    } else if book::is_flow(&extension) {
        match book::load(path) {
            Ok(flow) => (flow.title, flow.author, flow.description, flow.cover),
            Err(_) if extension == "epub" => {
                book::validate_archive(path)?;
                pages::describe(path).map(|(t, a, c)| (t, a, String::new(), c))?
            }
            Err(e) => return Err(e),
        }
    } else {
        let (title, author, cover) =
            pages::describe(path).with_context(|| format!("cannot open .{extension} files"))?;
        (title, author, String::new(), cover)
    };
    let title = if title.trim().is_empty() {
        path.file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    } else {
        title
    };
    let id = {
        let db = db();
        db.execute(
            "INSERT INTO books(title, author, description, series, links, cover, path, added) VALUES (?, ?, ?, '', '[]', '', ?, ?)",
            params![title, author, description, stored, db::now()],
        )?;
        let id = db.last_insert_rowid();
        db::index(
            &db,
            &format!("b{id}"),
            "",
            &title,
            &format!("{author} {description}"),
        )?;
        id
    };
    if let Some(cover) = cover {
        std::fs::write(cover_path(id)?, cover)?;
    }
    Ok(json!({ "id": id }))
}

/// Removes a download (the catalog entry stays) or a local book's entry.
/// Files outside the app's folder are never deleted.
pub fn remove(id: i64) -> Result<Value> {
    let db = db();
    let (path, remote): (Option<String>, bool) = db.query_row(
        "SELECT path, remote IS NOT NULL FROM books WHERE id = ?",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if let Some(path) = path.filter(|p| Path::new(p).is_relative()) {
        let _ = std::fs::remove_file(db::from_stored(&path));
    }
    db.execute(
        "DELETE FROM search_rows WHERE doc = ? AND part != ''",
        [format!("b{id}")],
    )?;
    if remote {
        db.execute("UPDATE books SET path = NULL WHERE id = ?", [id])?;
    } else {
        // Highlights and notes stay, with the title for export, as when a
        // catalog book disappears; book ids are never reused.
        db.execute(
            "INSERT OR REPLACE INTO mark_documents SELECT 'b' || id, title, author, '' FROM books
             WHERE id = ?1 AND EXISTS (SELECT 1 FROM marks WHERE doc = 'b' || ?1)",
            [id],
        )?;
        db.execute("DELETE FROM books WHERE id = ?", [id])?;
        db.execute("DELETE FROM search_rows WHERE doc = ?", [format!("b{id}")])?;
        let _ = std::fs::remove_file(cover_path(id)?);
    }
    Ok(json!({}))
}

pub fn cover(id: i64) -> Result<Vec<u8>> {
    let path = cover_path(id)?;
    if let Ok(bytes) = std::fs::read(&path) {
        return Ok(bytes);
    }
    let url: String = db().query_row("SELECT cover FROM books WHERE id = ?", [id], |r| r.get(0))?;
    if url.is_empty() {
        bail!("no cover");
    }
    let bytes = crate::opds::image(&url)?;
    std::fs::write(&path, &bytes)?;
    Ok(bytes)
}

/// A picture from the web, kept in the cache so articles read offline.
pub fn image(url: &str) -> Result<Vec<u8>> {
    use std::hash::{Hash, Hasher};
    if !url.starts_with("http") {
        bail!("not a web address");
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut hasher);
    let path = db::cache_dir("images")?.join(format!("{:016x}", hasher.finish()));
    if let Ok(bytes) = std::fs::read(&path) {
        return Ok(bytes);
    }
    let bytes = net::get(url)?;
    std::fs::write(&path, &bytes)?;
    // Trim only this disposable picture cache, never downloaded books/covers.
    static TRIM: std::sync::Mutex<i64> = std::sync::Mutex::new(0);
    if let Ok(mut last) = TRIM.try_lock()
        && db::now() - *last > 60
    {
        *last = db::now();
        let mut files: Vec<_> = std::fs::read_dir(db::cache_dir("images")?)?
            .flatten()
            .filter_map(|e| {
                let m = e.metadata().ok()?;
                m.is_file().then(|| (m.modified().ok(), m.len(), e.path()))
            })
            .collect();
        files.sort_by_key(|f| f.0);
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        for (_, size, file) in files {
            if total <= 512 << 20 {
                break;
            }
            if std::fs::remove_file(file).is_ok() {
                total = total.saturating_sub(size);
            }
        }
    }
    Ok(bytes)
}

pub fn set_finished(id: i64, finished: bool) -> Result<Value> {
    db().execute(
        "UPDATE books SET finished = ? WHERE id = ?",
        params![finished, id],
    )?;
    Ok(json!({}))
}

pub fn set_position(a: &Value) -> Result<Value> {
    db().execute(
        "UPDATE books SET position = ?, progress = ? WHERE id = ?",
        params![
            crate::text(a, "position")?,
            a["progress"].as_f64().unwrap_or(0.0),
            crate::int(a, "id")?
        ],
    )?;
    Ok(json!({}))
}

/// Opens a book in the engine for its format and returns what that engine's
/// reader needs, plus the saved position.
pub fn open(id: i64) -> Result<Value> {
    let (path, position, title): (Option<String>, Option<String>, String) = db().query_row(
        "SELECT path, position, title FROM books WHERE id = ?",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let path = db::from_stored(&path.context("the book is not downloaded")?);
    if !path.exists() {
        bail!("the file is gone: {}", path.display());
    }
    let extension = book::extension(&path);
    let mut info = if is_comic(&path) {
        comic::open(&path)?
    } else if book::is_flow(&extension) {
        match book::open(&path) {
            Ok(info) => info,
            // Fixed-layout and damaged EPUBs go to the page engine.
            Err(_) if extension == "epub" => {
                book::validate_archive(&path)?;
                pages::open(&path)?
            }
            Err(e) => return Err(e),
        }
    } else {
        pages::open(&path)?
    };
    db().execute(
        "UPDATE books SET opened = ? WHERE id = ?",
        params![db::now(), id],
    )?;
    if info["engine"] == "flow" {
        index_text(id, info["h"].as_i64().unwrap_or(-1));
    }
    info["id"] = json!(id);
    info["position"] = json!(position);
    info["title"] = json!(title);
    Ok(info)
}

/// Makes a book's text searchable from the library, once, in the background.
fn index_text(id: i64, h: i64) {
    // Keep a snapshot alive if the reader closes before indexing finishes.
    let Ok(flow) = book::get(h) else { return };
    crate::submit(move || {
        let _ = (|| -> Result<()> {
            let doc = format!("b{id}");
            if db()
                .query_row(
                    "SELECT 1 FROM search_rows WHERE doc = ? AND part != ''",
                    [&doc],
                    |_| Ok(()),
                )
                .optional()?
                .is_some()
            {
                return Ok(());
            }
            let chapters: Vec<String> = flow
                .chapters
                .iter()
                .map(|c| {
                    c.blocks
                        .iter()
                        .map(|b| b.text())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .collect();
            let mut db = db();
            let tx = db.transaction()?;
            let title: String =
                tx.query_row("SELECT title FROM books WHERE id = ?", [id], |r| r.get(0))?;
            tx.execute(
                "DELETE FROM search_rows WHERE doc = ? AND part != ''",
                [&doc],
            )?;
            for (i, text) in chapters.iter().enumerate() {
                db::index(&tx, &doc, &(i + 1).to_string(), &title, text)?;
            }
            Ok(tx.commit()?)
        })();
    });
}

pub fn marks(doc: Option<&str>) -> Result<Value> {
    let db = db();
    let mut stmt = db.prepare("SELECT id, doc, kind, pos, text, note, created FROM marks WHERE ?1 IS NULL OR doc = ?1 ORDER BY created")?;
    let rows = stmt
        .query_map([doc], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?, "doc": r.get::<_, String>(1)?, "kind": r.get::<_, String>(2)?,
                "pos": serde_json::from_str::<Value>(&r.get::<_, String>(3)?).unwrap_or(Value::Null),
                "text": r.get::<_, String>(4)?, "note": r.get::<_, String>(5)?, "created": r.get::<_, i64>(6)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!(rows))
}

pub fn mark_add(a: &Value) -> Result<Value> {
    let db = db();
    db.execute(
        "INSERT INTO marks(doc, kind, pos, text, note, created) VALUES (?, ?, ?, ?, ?, ?)",
        params![
            crate::text(a, "doc")?,
            crate::text(a, "kind")?,
            a["pos"].to_string(),
            a["text"].as_str().unwrap_or(""),
            a["note"].as_str().unwrap_or(""),
            db::now()
        ],
    )?;
    Ok(json!({ "id": db.last_insert_rowid() }))
}

pub fn mark_note(id: i64, note: &str) -> Result<Value> {
    db().execute("UPDATE marks SET note = ? WHERE id = ?", params![note, id])?;
    Ok(json!({}))
}

/// Replaces where a mark is and how it looks (its highlight color).
pub fn mark_pos(a: &Value) -> Result<Value> {
    db().execute(
        "UPDATE marks SET pos = ? WHERE id = ?",
        params![a["pos"].to_string(), crate::int(a, "id")?],
    )?;
    Ok(json!({}))
}

pub fn mark_delete(id: i64) -> Result<Value> {
    db().execute("DELETE FROM marks WHERE id = ?", [id])?;
    Ok(json!({}))
}

/// Writes one Markdown note per book or article that has highlights, notes
/// or bookmarks into `dir`. The files are rewritten whole each time.
pub fn export(dir: &str) -> Result<Value> {
    static BUSY: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    let owner = db::setting("export_owner").context("missing export identity")?;
    let prefix = format!("<!-- B-Reader export: {owner}:");
    let dir = Path::new(dir);
    std::fs::create_dir_all(dir)?;
    let db = db();
    let mut stmt =
        db.prepare("SELECT doc, kind, pos, text, note, created FROM marks ORDER BY doc, created")?;
    let rows: Vec<(String, String, String, String, String, i64)> = stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut written = 0;
    let mut managed = std::collections::HashSet::new();
    for group in rows.chunk_by(|a, b| a.0 == b.0) {
        let doc = &group[0].0;
        let id = doc.get(1..).and_then(|id| id.parse::<i64>().ok());
        let found = if doc.starts_with('b') && id.is_some() {
            // A book gone from the catalog keeps its title in mark_documents.
            db.query_row(
                "SELECT title, author, url FROM (
                    SELECT 0 o, title, author, '' url FROM books WHERE id = ?1
                    UNION ALL SELECT 1, title, author, url FROM mark_documents WHERE doc = 'b' || ?1)
                 ORDER BY o LIMIT 1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?
        } else if doc.starts_with('a') && id.is_some() {
            db.query_row(
                "SELECT title, author, url FROM articles WHERE id = ?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
        } else {
            db.query_row(
                "SELECT title, author, url FROM mark_documents WHERE doc = ?",
                [doc],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
        };
        let Some((title, author, url)) = found else {
            continue;
        };
        let marker = format!("{prefix}{doc} -->\n");
        let mut out = format!("{marker}# {title}\n\n");
        if !author.is_empty() {
            out += &format!("{author}\n\n");
        }
        if !url.is_empty() {
            out += &format!("<{url}>\n\n");
        }
        for (_, kind, pos, text, note, _) in group {
            let place = serde_json::from_str::<Value>(pos)
                .ok()
                .and_then(|p| p["label"].as_str().map(str::to_string))
                .unwrap_or_default();
            if kind == "bookmark" {
                out += &format!("- Bookmark: {place}\n\n");
                if !note.is_empty() {
                    out += &format!("{note}\n\n");
                }
                continue;
            }
            out += &format!("> {}\n\n", text.trim().replace('\n', "\n> "));
            if !note.is_empty() {
                out += &format!("{note}\n\n");
            }
            if !place.is_empty() {
                out += &format!("*{place}*\n\n");
            }
        }
        let mut name = String::new();
        for c in title.chars() {
            let c = if c.is_control() || "/\\:*?\"<>|".contains(c) {
                ' '
            } else {
                c
            };
            if name.len() + c.len_utf8() > 80 {
                break;
            }
            name.push(c);
        }
        let path = dir.join(format!("{} - B-Reader {owner}-{doc}.md", name.trim()));
        managed.insert(path.clone());
        let old = std::fs::read_to_string(&path).ok();
        if old.as_ref().is_some_and(|text| !text.starts_with(&marker)) {
            bail!("export would replace an existing note: {}", path.display());
        }
        if old.as_deref() != Some(&out) {
            let part = path.with_extension("part");
            std::fs::write(&part, out)?;
            std::fs::rename(part, &path)?;
        }
        written += 1;
    }
    // Legacy exports and other installations' files are never ours to remove.
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if managed.contains(&entry.path())
            || !entry.file_type()?.is_file()
            || !entry
                .file_name()
                .to_string_lossy()
                .contains(&format!("B-Reader {owner}-"))
        {
            continue;
        }
        use std::io::BufRead;
        let mut first = String::new();
        std::io::BufReader::new(std::fs::File::open(entry.path())?).read_line(&mut first)?;
        if first.starts_with(&prefix) {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(json!({ "notes": written }))
}
