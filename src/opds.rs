//! The book server, through its OPDS catalog: the whole catalog is copied
//! into the books table so the library lists and searches offline.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::db::{self, db};
use crate::net;

/// Catalog feeds fetched per sync at most.
const MAX_FEEDS: usize = 400;

/// Formats in the order we prefer to download them, by media type.
const FORMATS: &[(&str, &str)] = &[
    ("application/epub+zip", "epub"),
    ("application/x-mobi8-ebook", "azw3"),
    ("application/vnd.amazon.ebook", "azw3"),
    ("application/x-mobipocket-ebook", "mobi"),
    ("application/x-fictionbook+xml", "fb2"),
    ("text/fb2+xml", "fb2"),
    ("application/pdf", "pdf"),
    ("application/vnd.comicbook+zip", "cbz"),
    ("application/x-cbz", "cbz"),
    ("application/vnd.comicbook-rar", "cbr"),
    ("application/x-cbr", "cbr"),
    ("application/x-cb7", "cb7"),
    ("application/oxps", "xps"),
    ("application/vnd.ms-xpsdocument", "xps"),
    ("text/markdown", "md"),
    ("text/html", "html"),
    ("text/plain", "txt"),
];

/// Bytes received and expected for each running download.
static PROGRESS: Mutex<Option<HashMap<i64, (u64, u64)>>> = Mutex::new(None);

fn request(url: &str) -> Result<ureq::http::Response<ureq::Body>> {
    let mut request = net::agent().get(url);
    let origin = |u: &str| url::Url::parse(u).ok().map(|u| u.origin());
    let configured = db::setting("opds_url").unwrap_or_default();
    let configured = if configured.contains("://") {
        configured
    } else {
        format!("https://{configured}")
    };
    if origin(url).is_some()
        && origin(url) == origin(configured.trim())
        && let (Some(user), Some(password)) = (
            db::setting("opds_user").filter(|u| !u.is_empty()),
            db::setting("opds_password"),
        )
    {
        use base64::Engine;
        let token = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
        request = request.header("Authorization", format!("Basic {token}"));
    }
    request.call().map_err(net::clean)
}

/// Catalog pictures use the same origin-scoped credentials as downloads.
pub fn image(url: &str) -> Result<Vec<u8>> {
    request(url)?
        .body_mut()
        .with_config()
        .limit(64 << 20)
        .read_to_vec()
        .map_err(net::clean)
}

fn fetch(url: &str) -> Result<String> {
    request(url)?
        .body_mut()
        .with_config()
        .limit(64 << 20)
        .read_to_string()
        .map_err(net::clean)
}

struct Entry {
    id: String,
    title: String,
    author: String,
    description: String,
    series: String,
    cover: String,
    /// Downloadable files: (media type, address).
    files: Vec<(String, String)>,
}

fn named<'a, 'i>(node: roxmltree::Node<'a, 'i>, name: &str) -> Vec<roxmltree::Node<'a, 'i>> {
    node.children()
        .filter(|n| n.tag_name().name() == name)
        .collect()
}

/// One catalog feed: its books and the feeds it leads to.
fn parse(base: &str, text: &str) -> Result<(Vec<Entry>, Vec<String>)> {
    let doc = roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    )?;
    let root = doc.root_element();
    if root.tag_name().name() != "feed" {
        bail!("not an OPDS catalog");
    }
    let all_text = |node: roxmltree::Node| {
        node.descendants()
            .filter(|n| n.is_text())
            .filter_map(|n| n.text())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let squeeze = |s: String| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let is_feed = |kind: &str| kind.contains("atom+xml") && !kind.contains("type=entry");
    let (mut entries, mut feeds) = (vec![], vec![]);
    for link in named(root, "link") {
        if link.attribute("rel") == Some("next") {
            let next = link
                .attribute("href")
                .filter(|h| !h.trim().is_empty())
                .and_then(|h| net::join(base, h))
                .context("invalid next catalog page")?;
            feeds.push(next);
        }
    }
    for entry in named(root, "entry") {
        let (mut files, mut cover, mut thumbnail) = (vec![], String::new(), String::new());
        for link in named(entry, "link") {
            let Some(href) = link.attribute("href").and_then(|h| net::join(base, h)) else {
                continue;
            };
            let (rel, kind) = (
                link.attribute("rel").unwrap_or(""),
                link.attribute("type").unwrap_or(""),
            );
            if rel.starts_with("http://opds-spec.org/acquisition") {
                // Calibre-Web also offers Kobo's EPUB variant under the same type.
                let kind = if link.attribute("title") == Some("KEPUB") {
                    "application/kepub+zip"
                } else {
                    kind
                };
                files.push((kind.to_string(), href));
            } else if rel == "http://opds-spec.org/image" {
                cover = href;
            } else if rel == "http://opds-spec.org/image/thumbnail" {
                thumbnail = href;
            } else if is_feed(kind)
                && !matches!(rel, "self" | "start" | "up" | "search" | "alternate")
            {
                feeds.push(href);
            }
        }
        if files.is_empty() {
            continue;
        }
        let body = named(entry, "content")
            .first()
            .or(named(entry, "summary").first())
            .map(|n| all_text(*n))
            .unwrap_or_default();
        // Calibre-Web writes the series as a "SERIES: name [n]" line of the description.
        let (mut series, mut description) = (String::new(), vec![]);
        for line in body.lines().map(str::trim).filter(|l| !l.is_empty()) {
            match line.strip_prefix("SERIES:") {
                Some(s) => series = s.trim().to_string(),
                None if line.starts_with("TAGS:") || line.starts_with("RATING:") => {}
                None => description.push(line),
            }
        }
        let id = named(entry, "id")
            .first()
            .and_then(|n| n.text())
            .unwrap_or("")
            .trim()
            .to_string();
        entries.push(Entry {
            id: if id.is_empty() {
                files[0].1.clone()
            } else {
                id
            },
            title: squeeze(
                named(entry, "title")
                    .first()
                    .map(|n| all_text(*n))
                    .unwrap_or_default(),
            ),
            author: named(entry, "author")
                .iter()
                .map(|a| squeeze(all_text(*a)))
                .filter(|a| !a.is_empty())
                .collect::<Vec<_>>()
                .join(", "),
            description: description.join("\n"),
            series,
            cover: if cover.is_empty() { thumbnail } else { cover },
            files,
        });
    }
    Ok((entries, feeds))
}

/// One catalog sync at a time: each prunes the books its own walk missed.
static SYNC: Mutex<()> = Mutex::new(());

/// Walks the catalog from its root and mirrors every book into the table.
pub fn sync() -> Result<Value> {
    let _sync = SYNC.lock().unwrap_or_else(|e| e.into_inner());
    let root = db::setting("opds_url")
        .filter(|u| !u.trim().is_empty())
        .context("no book server set")?;
    let root = root.trim().to_string();
    let root = if root.contains("://") {
        root
    } else {
        format!("https://{root}")
    };
    // People type the site's address; the catalog is usually at /opds.
    let read = |url: &str| parse(url, &fetch(url)?);
    let (root, first) = match read(&root) {
        Ok(page) => (root, page),
        Err(e) => {
            let guess = format!("{}/opds", root.trim_end_matches('/'));
            let page = read(&guess).map_err(|_| e)?;
            (guess, page)
        }
    };
    let mut seen_feeds = HashSet::from([root]);
    let mut queue = VecDeque::new();
    let mut books: HashMap<String, Entry> = HashMap::new();
    let mut partial = false;
    let mut page = first;
    loop {
        let (entries, feeds) = page;
        for entry in entries {
            books.entry(entry.id.clone()).or_insert(entry);
        }
        for feed in feeds {
            if seen_feeds.len() < MAX_FEEDS {
                if seen_feeds.insert(feed.clone()) {
                    queue.push_back(feed);
                }
            } else if !seen_feeds.contains(&feed) {
                partial = true;
            }
        }
        let Some(url) = queue.pop_front() else { break };
        page = read(&url)?;
    }
    let entries: Vec<_> = books.values().collect();
    for batch in entries.chunks(200) {
        let mut db = db();
        let tx = db.transaction()?;
        // An upsert consumes an autoincrement id even for an unchanged row.
        for book in batch {
            let links = serde_json::to_string(&book.files)?;
            let fields = params![
                book.id,
                book.title,
                book.author,
                book.description,
                book.series,
                links,
                book.cover
            ];
            let found: Option<(i64, bool)> = tx
                .prepare_cached(
                    "SELECT id, (title,author,description,series,links,cover) = (?2,?3,?4,?5,?6,?7)
                 FROM books WHERE remote = ?1",
                )?
                .query_row(fields, |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let id = match found {
                Some((_, true)) => continue,
                Some((id, false)) => {
                    tx.prepare_cached(
                        "UPDATE books SET title = ?2, author = ?3, description = ?4, series = ?5, links = ?6, cover = ?7
                         WHERE remote = ?1",
                    )?.execute(fields)?;
                    id
                }
                None => {
                    tx.prepare_cached(
                        "INSERT INTO books(remote, title, author, description, series, links, cover, added)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, unixepoch())",
                    )?.insert(fields)?
                }
            };
            db::index(
                &tx,
                &format!("b{id}"),
                "",
                &book.title,
                &format!("{} {} {}", book.author, book.series, book.description),
            )?;
        }
        tx.commit()?;
        drop(db);
        std::thread::yield_now();
    }
    if !partial {
        let mut db = db();
        let tx = db.transaction()?;
        // Books gone from the server stay only if they were downloaded.
        let gone: Vec<(i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, remote FROM books WHERE remote IS NOT NULL AND path IS NULL",
            )?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        let mut removed = vec![];
        for (id, _) in gone
            .iter()
            .filter(|(_, remote)| !books.contains_key(remote))
        {
            // Highlights stay, with the title for export; ids are never reused.
            tx.execute(
                "INSERT OR REPLACE INTO mark_documents SELECT 'b' || id, title, author, '' FROM books
                 WHERE id = ?1 AND EXISTS (SELECT 1 FROM marks WHERE doc = 'b' || ?1)",
                [id],
            )?;
            tx.execute("DELETE FROM books WHERE id = ?", [id])?;
            tx.execute("DELETE FROM search_rows WHERE doc = ?", [format!("b{id}")])?;
            removed.push(*id);
        }
        tx.commit()?;
        drop(db);
        for id in removed {
            let _ = std::fs::remove_file(crate::library::cover_path(id)?);
        }
    }
    Ok(json!({ "books": books.len(), "partial": partial }))
}

/// The extension we would save a media type as, and how much we prefer it.
fn format(kind: &str) -> Option<(usize, &'static str)> {
    let kind = kind.split(';').next().unwrap_or("").trim();
    FORMATS
        .iter()
        .position(|(mime, _)| *mime == kind)
        .map(|i| (i, FORMATS[i].1))
}

/// Downloads the best available file of a catalog book; returns when it is saved.
pub fn download(id: i64) -> Result<Value> {
    let (links, remote): (String, Option<String>) =
        db().query_row("SELECT links, remote FROM books WHERE id = ?", [id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    let files: Vec<(String, String)> = serde_json::from_str(&links)?;
    let (_, extension, url) = files
        .iter()
        .filter_map(|(kind, url)| format(kind).map(|(rank, ext)| (rank, ext, url)))
        .min()
        .context("the server offers no format this app reads")?;
    let dir = db::data_dir().join("books");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{id}.{extension}"));
    sweep_parts(&dir);
    // Each attempt (in this or another app process) owns its own file and
    // publishes it whole with one rename.
    static ATTEMPT: AtomicU64 = AtomicU64::new(0);
    let part = dir.join(format!(
        ".{id}.{}.{}.part",
        std::process::id(),
        ATTEMPT.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| -> Result<()> {
        let response = request(url)?;
        let total = response.body().content_length().unwrap_or(0);
        let mut reader = response.into_body().into_reader();
        let mut file = std::fs::File::create_new(&part)?;
        let mut buffer = vec![0u8; 64 << 10];
        let mut got = 0u64;
        loop {
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            file.write_all(&buffer[..n])?;
            got += n as u64;
            PROGRESS
                .lock()
                .unwrap()
                .get_or_insert_default()
                .insert(id, (got, total));
        }
        if got == 0 || (total > 0 && got != total) {
            bail!("the download was cut short");
        }
        file.sync_all()?;
        Ok(())
    })();
    PROGRESS.lock().unwrap().get_or_insert_default().remove(&id);
    // Publish under the database lock, and only if the row is still the
    // catalog entry this download started for (a sync may have pruned it).
    let published = result.and_then(|()| {
        let db = db();
        let same = db
            .query_row(
                "SELECT 1 FROM books WHERE id = ? AND remote IS ?",
                params![id, remote],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !same {
            bail!("the book left the catalog during the download");
        }
        std::fs::rename(&part, &path)?;
        db.execute(
            "UPDATE books SET path = ? WHERE id = ?",
            params![db::to_stored(&path), id],
        )?;
        Ok(())
    });
    if let Err(e) = published {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    Ok(json!({}))
}

/// Removes download files a crashed attempt left behind (older than a day).
fn sweep_parts(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age.as_secs() > 86400);
        if old && e.file_name().to_string_lossy().ends_with(".part") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

pub fn progress(id: i64) -> Value {
    match PROGRESS.lock().unwrap().get_or_insert_default().get(&id) {
        Some((got, total)) => json!({ "got": got, "total": total }),
        None => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_calibre_web() {
        let feed = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <link rel="start" href="/opds" type="application/atom+xml;profile=opds-catalog;kind=navigation"/>
  <link rel="next" href="/opds/new?offset=60" type="application/atom+xml;profile=opds-catalog"/>
  <entry><title>Recently added</title><link href="/opds/new" type="application/atom+xml;profile=opds-catalog"/><id>/opds/new</id></entry>
  <entry><title>Chapterhouse:  Dune</title><id>urn:uuid:6fe5</id><author><name>Frank Herbert</name></author>
    <content type="xhtml"><div xmlns="http://www.w3.org/1999/xhtml">
    SERIES: Dune [6]<br/>
    <p>The last one.</p></div></content>
    <link type="image/jpeg" href="/opds/cover/24" rel="http://opds-spec.org/image"/>
    <link rel="http://opds-spec.org/acquisition" href="/opds/download/24/kepub/" title="KEPUB" type="application/epub+zip"/>
    <link rel="http://opds-spec.org/acquisition" href="/opds/download/24/epub/" title="EPUB" type="application/epub+zip"/>
  </entry></feed>"#;
        let (entries, feeds) = parse("https://books.example/opds", feed).unwrap();
        assert_eq!(
            feeds,
            [
                "https://books.example/opds/new?offset=60",
                "https://books.example/opds/new"
            ]
        );
        let e = &entries[0];
        assert_eq!(
            (
                e.title.as_str(),
                e.author.as_str(),
                e.series.as_str(),
                e.description.as_str()
            ),
            (
                "Chapterhouse: Dune",
                "Frank Herbert",
                "Dune [6]",
                "The last one."
            )
        );
        assert_eq!(e.cover, "https://books.example/opds/cover/24");
        let best = e
            .files
            .iter()
            .filter_map(|(k, u)| format(k).map(|(r, x)| (r, x, u)))
            .min()
            .unwrap();
        assert_eq!(
            (best.1, best.2.as_str()),
            ("epub", "https://books.example/opds/download/24/epub/")
        );
    }
}
