//! Feeds through FreshRSS's Google Reader API. The server stays the source
//! of truth; read and star changes made here are queued and sent on the next push.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};
use rusqlite::params;
use serde_json::{Value, json};

use crate::db::{self, db};
use crate::html::{self, Resolve};
use crate::net;

const READ: &str = "user/-/state/com.google/read";
const STARRED: &str = "user/-/state/com.google/starred";
const READING_LIST: &str = "user/-/state/com.google/reading-list";
/// Read, unstarred articles are dropped this long after publication.
const KEEP_READ: i64 = 30 * 86400;

/// One sync or push at a time.
static BUSY: Mutex<()> = Mutex::new(());
/// One full-text pass at a time, outside `BUSY`.
static FULL_TEXT: AtomicBool = AtomicBool::new(false);

/// What the API's refusals mean to the person signing in or syncing.
fn api_error(e: ureq::Error, refused: &str) -> anyhow::Error {
    match e {
        ureq::Error::StatusCode(401 | 403) => anyhow::anyhow!("{refused}"),
        ureq::Error::StatusCode(503) => anyhow::anyhow!(
            "the server's API is turned off; in FreshRSS, turn on Administration → Authentication → Allow API access"
        ),
        e => net::clean(e),
    }
}

fn account() -> Result<(String, String)> {
    match (db::setting("feeds_url"), db::setting("feeds_auth")) {
        (Some(url), Some(auth)) => Ok((url, auth)),
        _ => bail!("not signed in to a feed server"),
    }
}

fn api_base(url: &str) -> String {
    let url = url.trim().trim_end_matches('/');
    let url = url.split("/api/greader.php").next().unwrap_or(url);
    let url = if url.contains("://") {
        url.to_string()
    } else {
        format!("https://{url}")
    };
    format!("{url}/api/greader.php")
}

pub fn login(url: &str, user: &str, password: &str) -> Result<Value> {
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    let base = api_base(url);
    let body = net::agent()
        .post(format!("{base}/accounts/ClientLogin"))
        .send_form([("Email", user), ("Passwd", password)])
        .map_err(|e| api_error(e, "wrong user name or API password"))?
        .body_mut()
        .read_to_string()
        .map_err(net::clean)?;
    let auth = body
        .lines()
        .find_map(|l| l.strip_prefix("Auth="))
        .context("the server did not sign in; is its API enabled?")?;
    if db::setting("feeds_url").as_deref() != Some(&base)
        || db::setting("feeds_user").as_deref() != Some(user)
    {
        logout_locked()?;
    }
    db::set_setting("feeds_url", &base)?;
    db::set_setting("feeds_user", user)?;
    db::set_setting("feeds_auth", auth)?;
    Ok(json!({}))
}

pub fn logout() -> Result<Value> {
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    logout_locked()
}

fn logout_locked() -> Result<Value> {
    let mut db = db();
    let tx = db.transaction()?;
    let prefix: String = tx.query_row(
        "SELECT 'saved-' || lower(hex(randomblob(8))) || '-'",
        [],
        |r| r.get(0),
    )?;
    // Retain annotations with their metadata, isolated from a future account
    // whose article ids may overlap this one's.
    tx.execute("INSERT INTO mark_documents SELECT ?1 || m.doc, coalesce(a.title,'Saved article'), coalesce(a.author,''), coalesce(a.url,'')
        FROM (SELECT DISTINCT doc FROM marks WHERE doc LIKE 'a%') m
        LEFT JOIN articles a ON m.doc = 'a' || a.id", [&prefix])?;
    tx.execute(
        "UPDATE marks SET doc = ? || doc WHERE doc LIKE 'a%'",
        [&prefix],
    )?;
    tx.execute_batch(
        "DELETE FROM settings WHERE key IN ('feeds_url', 'feeds_user', 'feeds_auth', 'feeds_synced');
         DELETE FROM search_rows WHERE doc LIKE 'a%';
         DELETE FROM feeds; DELETE FROM articles; DELETE FROM actions;",
    )?;
    tx.commit()?;
    Ok(json!({}))
}

const SIGN_IN_AGAIN: &str = "the server refused the sign-in; sign in again in Settings";

fn get(path: &str, query: &[(&str, &str)]) -> Result<String> {
    let (base, auth) = account()?;
    net::agent()
        .get(format!("{base}/reader/api/0/{path}"))
        .header("Authorization", format!("GoogleLogin auth={auth}"))
        .query_pairs(query.iter().copied())
        .call()
        .map_err(|e| api_error(e, SIGN_IN_AGAIN))?
        .body_mut()
        .with_config()
        .limit(64 << 20)
        .read_to_string()
        .map_err(net::clean)
}

fn post(path: &str, form: &[(&str, String)]) -> Result<String> {
    let (base, auth) = account()?;
    net::agent()
        .post(format!("{base}/reader/api/0/{path}"))
        .header("Authorization", format!("GoogleLogin auth={auth}"))
        .send_form(form.iter().map(|(k, v)| (*k, v.as_str())))
        .map_err(|e| api_error(e, SIGN_IN_AGAIN))?
        .body_mut()
        .with_config()
        .limit(256 << 20)
        .read_to_string()
        .map_err(net::clean)
}

/// Every item id in `stream`, leaving out those tagged `exclude`.
fn ids(stream: &str, exclude: Option<&str>) -> Result<HashSet<i64>> {
    let mut out = HashSet::new();
    let mut continuation = String::new();
    let mut seen = HashSet::new();
    for _ in 0..50 {
        let mut query = vec![("output", "json"), ("s", stream), ("n", "10000")];
        if let Some(x) = exclude {
            query.push(("xt", x));
        }
        if !continuation.is_empty() {
            query.push(("c", &continuation));
        }
        let v: Value = serde_json::from_str(&get("stream/items/ids", &query)?)?;
        // Missing ids are treated as read or unstarred. Never reconcile a partial list.
        for item in v["itemRefs"].as_array().context("invalid article list")? {
            let id = item["id"]
                .as_str()
                .and_then(|id| id.parse::<i64>().ok())
                .context("invalid article id")?;
            out.insert(id);
        }
        match v.get("continuation") {
            None => return Ok(out),
            Some(Value::String(c)) if c.is_empty() => return Ok(out),
            Some(Value::String(c)) if seen.insert(c.clone()) => continuation.clone_from(c),
            _ => bail!("invalid article list continuation"),
        }
    }
    bail!("too many article pages to sync safely")
}

/// Sends queued changes. Later changes to the same article and tag win.
pub fn push() -> Result<Value> {
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    push_locked()
}

fn push_locked() -> Result<Value> {
    let (last, groups) = {
        let db = db();
        let mut stmt = db.prepare("SELECT seq, article, tag, set_ FROM actions ORDER BY seq")?;
        let mut last = 0;
        let mut latest: HashMap<(i64, String), bool> = HashMap::new();
        for row in stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, bool>(3)?,
            ))
        })? {
            let (seq, article, tag, set) = row?;
            last = seq;
            latest.insert((article, tag), set);
        }
        let mut groups: HashMap<(String, bool), Vec<i64>> = HashMap::new();
        for ((article, tag), set) in latest {
            groups.entry((tag, set)).or_default().push(article);
        }
        (last, groups)
    };
    if groups.is_empty() {
        return Ok(json!({ "sent": 0 }));
    }
    let token = token()?;
    let mut sent = 0;
    for ((tag, set), articles) in groups {
        for chunk in articles.chunks(200) {
            let mut form = vec![
                ("T", token.clone()),
                (if set { "a" } else { "r" }, tag.clone()),
            ];
            form.extend(chunk.iter().map(|id| ("i", id.to_string())));
            if post("edit-tag", &form)?.trim() != "OK" {
                bail!("the server did not confirm the article changes");
            }
            sent += chunk.len();
        }
    }
    db().execute("DELETE FROM actions WHERE seq <= ?", [last])?;
    Ok(json!({ "sent": sent }))
}

fn plain(html: &str) -> String {
    html::parse(
        html,
        &Resolve {
            image: &|s| s.into(),
            link: &|_| None,
        },
    )
    .text()
}

/// The value of a tag's attribute, as written (only `&amp;` decoded).
fn attribute(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(found) = lower[from..].find(name) {
        let start = from + found;
        from = start + name.len();
        if !lower[..start].ends_with(|c: char| c.is_ascii_whitespace()) {
            continue;
        }
        let Some(rest) = tag[from..].trim_start().strip_prefix('=') else {
            continue;
        };
        let rest = rest.trim_start();
        let value = match rest.chars().next() {
            Some(quote @ ('"' | '\'')) => rest[1..].split(quote).next(),
            _ => rest
                .split(|c: char| c.is_ascii_whitespace() || c == '>')
                .next(),
        };
        return value.map(|v| v.replace("&amp;", "&"));
    }
    None
}

/// The first picture in an article worth showing beside it in a list:
/// not inline data and not a one-pixel tracker.
fn first_picture(html: &str, base: &str) -> String {
    let mut rest = html;
    while let Some(at) = rest.find("<img") {
        // A tag cut off by the excerpt's end is left alone.
        let Some(end) = rest[at..].find('>').map(|e| at + e) else {
            break;
        };
        let tag = &rest[at..end];
        rest = &rest[end..];
        let tiny = ["width", "height"].iter().any(|a| {
            attribute(tag, a).is_some_and(|v| v.trim().parse::<f64>().is_ok_and(|n| n < 32.0))
        });
        if let Some(src) = attribute(tag, "src").filter(|_| !tiny)
            && let Some(url) = net::join(base, src.trim())
                .or_else(|| Some(src.trim().to_string()))
                .filter(|u| u.starts_with("http"))
        {
            return url;
        }
    }
    String::new()
}

/// The server's write token.
fn token() -> Result<String> {
    Ok(get("token", &[])?.trim().to_string())
}

/// Subscribes to a feed, or to the feed a site's page names, and files it
/// under `category` when one is given.
pub fn subscribe(url: &str, category: &str) -> Result<Value> {
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    let url = url.trim();
    if url.is_empty() {
        bail!("enter the address of a feed or a website");
    }
    let url = if url.contains("://") {
        url.to_string()
    } else {
        format!("https://{url}")
    };
    let token = token()?;
    let v: Value = serde_json::from_str(&post(
        "subscription/quickadd",
        &[("T", token.clone()), ("quickadd", url)],
    )?)
    .context("the server did not answer as expected")?;
    let Some(stream) = v["streamId"].as_str() else {
        match v["error"].as_str() {
            Some(e) if !e.trim().is_empty() => bail!("{}", e.trim()),
            _ => bail!("no feed found at that address"),
        }
    };
    if !category.trim().is_empty() {
        post(
            "subscription/edit",
            &[
                ("T", token),
                ("ac", "edit".into()),
                ("s", stream.into()),
                ("a", format!("user/-/label/{}", category.trim())),
            ],
        )?;
    }
    Ok(json!({ "id": stream, "title": v["streamName"] }))
}

/// Renames a feed or moves it to another category, on the server and here.
pub fn edit_feed(a: &Value) -> Result<Value> {
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    let id = crate::text(a, "id")?;
    let title = a["title"].as_str().map(str::trim).filter(|t| !t.is_empty());
    let category = a["category"]
        .as_str()
        .map(str::trim)
        .filter(|c| !c.is_empty());
    let mut form = vec![("T", token()?), ("ac", "edit".into()), ("s", id.into())];
    if let Some(title) = title {
        form.push(("t", title.into()));
    }
    if let Some(category) = category {
        form.push(("a", format!("user/-/label/{category}")));
    }
    post("subscription/edit", &form)?;
    let db = db();
    if let Some(title) = title {
        db.execute("UPDATE feeds SET title = ? WHERE id = ?", [title, id])?;
    }
    if let Some(category) = category {
        db.execute("UPDATE feeds SET category = ? WHERE id = ?", [category, id])?;
    }
    Ok(json!({}))
}

/// Unsubscribes on the server, which deletes the feed's articles there. Here
/// they go too, except those with highlights or notes.
pub fn unsubscribe(id: &str) -> Result<Value> {
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    post(
        "subscription/edit",
        &[
            ("T", token()?),
            ("ac", "unsubscribe".into()),
            ("s", id.into()),
        ],
    )?;
    let mut db = db();
    let tx = db.transaction()?;
    let gone = "SELECT id FROM articles WHERE feed = ?1 AND NOT EXISTS (SELECT 1 FROM marks WHERE doc = 'a' || articles.id)";
    tx.execute(
        &format!("DELETE FROM search_rows WHERE doc IN (SELECT 'a' || id FROM ({gone}))"),
        [id],
    )?;
    tx.execute(
        &format!("DELETE FROM actions WHERE article IN ({gone})"),
        [id],
    )?;
    tx.execute(&format!("DELETE FROM articles WHERE id IN ({gone})"), [id])?;
    tx.execute("DELETE FROM feeds WHERE id = ?", [id])?;
    tx.commit()?;
    Ok(json!({}))
}

pub fn sync() -> Result<Value> {
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    push_locked()?;
    let subscriptions: Value =
        serde_json::from_str(&get("subscription/list", &[("output", "json")])?)?;
    let subscriptions = subscriptions["subscriptions"]
        .as_array()
        .context("invalid feed list")?;
    if subscriptions
        .iter()
        .any(|s| s["id"].as_str().is_none_or(str::is_empty))
    {
        bail!("invalid feed id");
    }
    let unread = ids(READING_LIST, Some(READ))?;
    let starred = ids(STARRED, None)?;

    let have: HashMap<i64, (bool, bool)> = {
        let db = db();
        let mut stmt = db.prepare("SELECT id, read, starred FROM articles")?;
        stmt.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
            .collect::<rusqlite::Result<_>>()?
    };
    let missing: Vec<i64> = unread
        .union(&starred)
        .filter(|id| !have.contains_key(id))
        .copied()
        .collect();
    let mut added = 0;
    for chunk in missing.chunks(200) {
        let form: Vec<(&str, String)> = chunk.iter().map(|id| ("i", id.to_string())).collect();
        let v: Value = serde_json::from_str(&post("stream/items/contents?output=json", &form)?)?;
        // HTML extraction belongs outside the database critical section.
        let mut requested: HashSet<_> = chunk.iter().copied().collect();
        let prepared = v["items"]
            .as_array()
            .context("invalid article contents")?
            .iter()
            .map(|item| {
                let id = item["id"]
                    .as_str()
                    .and_then(|s| i64::from_str_radix(s.rsplit('/').next()?, 16).ok())
                    .context("invalid article content id")?;
                if !requested.remove(&id) {
                    bail!("unexpected or duplicate article");
                }
                let content = item["summary"]["content"]
                    .as_str()
                    .or(item["content"]["content"].as_str())
                    .unwrap_or("");
                Ok((
                    item,
                    id,
                    plain(item["title"].as_str().unwrap_or(""))
                        .trim()
                        .to_string(),
                    content,
                    plain(content),
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut db = db();
        let tx = db.transaction()?;
        for (item, id, title, content, body) in prepared {
            let url = item["canonical"][0]["href"]
                .as_str()
                .or(item["alternate"][0]["href"].as_str())
                .unwrap_or("");
            tx.prepare_cached(
                "INSERT INTO articles(id, feed, title, author, url, published, content, read, starred)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )?.execute(
                params![id, item["origin"]["streamId"].as_str().unwrap_or(""), title, item["author"].as_str().unwrap_or(""), url,
                    item["published"].as_i64().unwrap_or(0), content, !unread.contains(&id), starred.contains(&id)],
            )?;
            db::index(&tx, &format!("a{id}"), "", &title, &body)?;
            added += 1;
        }
        tx.commit()?;
    }
    {
        let mut db = db();
        let tx = db.transaction()?;
        tx.execute("DELETE FROM feeds", [])?;
        for s in subscriptions {
            tx.execute(
                "INSERT OR REPLACE INTO feeds(id, title, url, site, category, icon) VALUES (?, ?, ?, ?, ?, ?)",
                params![
                    s["id"].as_str().unwrap_or(""),
                    plain(s["title"].as_str().unwrap_or("")).trim(),
                    s["url"].as_str().unwrap_or(""),
                    s["htmlUrl"].as_str().unwrap_or(""),
                    s["categories"][0]["label"].as_str().unwrap_or(""),
                    s["iconUrl"].as_str().filter(|u| u.starts_with("http")).unwrap_or("")
                ],
            )?;
        }
        let mut update =
            tx.prepare_cached("UPDATE articles SET read = ?, starred = ? WHERE id = ?")?;
        for (id, (was_read, was_starred)) in &have {
            let (read, star) = (!unread.contains(id), starred.contains(id));
            if read != *was_read || star != *was_starred {
                update.execute(params![read, star, id])?;
            }
        }
        drop(update);
        // Changes made during HTTP requests are newer than this snapshot.
        // Keep them visible and queued until a later push acknowledges them.
        tx.execute_batch(
            "UPDATE articles SET read = (SELECT set_ FROM actions WHERE article = articles.id AND tag = 'user/-/state/com.google/read' ORDER BY seq DESC LIMIT 1)
             WHERE EXISTS (SELECT 1 FROM actions WHERE article = articles.id AND tag = 'user/-/state/com.google/read');
             UPDATE articles SET starred = (SELECT set_ FROM actions WHERE article = articles.id AND tag = 'user/-/state/com.google/starred' ORDER BY seq DESC LIMIT 1)
             WHERE EXISTS (SELECT 1 FROM actions WHERE article = articles.id AND tag = 'user/-/state/com.google/starred');",
        )?;
        let cutoff = db::now() - KEEP_READ;
        tx.execute("DELETE FROM search_rows WHERE doc IN (SELECT 'a' || id FROM articles WHERE read AND NOT starred AND published < ? AND NOT EXISTS (SELECT 1 FROM marks WHERE doc = 'a' || articles.id))", [cutoff])?;
        tx.execute("DELETE FROM articles WHERE read AND NOT starred AND published < ? AND NOT EXISTS (SELECT 1 FROM marks WHERE doc = 'a' || articles.id)", [cutoff])?;
        tx.commit()?;
    }
    db::set_setting("feeds_synced", &db::now().to_string())?;
    drop(_busy);

    // Feeds set to "always full text": fetch what is new, so it reads offline.
    // Website requests can take minutes; the sync answers first.
    if !FULL_TEXT.swap(true, Ordering::AcqRel) {
        crate::submit(|| {
            struct Done;
            impl Drop for Done {
                fn drop(&mut self) {
                    FULL_TEXT.store(false, Ordering::Release);
                }
            }
            let _done = Done;
            let _ = fetch_wanted();
        });
    }
    Ok(json!({ "added": added, "unread": unread.len() }))
}

/// Full text for up to 40 new unread articles of "always full text" feeds.
/// A page that fails waits an hour before the next try.
fn fetch_wanted() -> Result<()> {
    let wanted: Vec<(i64, String)> = {
        let db = db();
        let mut stmt = db.prepare(
            "SELECT id, url FROM articles WHERE NOT read AND full IS NULL AND url != '' AND full_retry < unixepoch()
             AND feed IN (SELECT substr(key, 10) FROM settings WHERE key LIKE 'fulltext:%' AND value = '1')
             ORDER BY published DESC LIMIT 40",
        )?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    for (id, url) in wanted {
        if fetch_full(id, &url).is_err() {
            db().execute(
                "UPDATE articles SET full_retry = ? WHERE id = ? AND url = ?",
                params![db::now() + 3600, id, url],
            )?;
        }
    }
    Ok(())
}

/// Downloads the article's page and keeps its readable part.
fn fetch_full(id: i64, url: &str) -> Result<String> {
    let page = String::from_utf8_lossy(&net::get(url)?).into_owned();
    let article = dom_smoothie::Readability::new(page, Some(url), None)
        .and_then(|mut r| r.parse())
        .map_err(|e| anyhow::anyhow!("no readable text found: {e}"))?;
    let content = article.content.to_string();
    db().execute(
        "UPDATE articles SET full = ?, full_retry = 0 WHERE id = ? AND url = ?",
        params![content, id, url],
    )?;
    Ok(content)
}

pub fn list() -> Result<Value> {
    let db = db();
    let mut stmt = db.prepare(
        "SELECT f.id, f.title, f.category, f.site,
                (SELECT count(*) FROM articles a WHERE a.feed = f.id AND NOT a.read), f.icon
         FROM feeds f ORDER BY f.category COLLATE NOCASE, f.title COLLATE NOCASE",
    )?;
    let feeds = stmt
        .query_map([], |r| Ok(json!({ "id": r.get::<_, String>(0)?, "title": r.get::<_, String>(1)?, "category": r.get::<_, String>(2)?, "site": r.get::<_, String>(3)?, "unread": r.get::<_, i64>(4)?, "icon": r.get::<_, String>(5)? })))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let count = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0));
    Ok(json!({
        "feeds": feeds,
        "unread": count("SELECT count(*) FROM articles WHERE NOT read")?,
        "starred": count("SELECT count(*) FROM articles WHERE starred")?,
        "pending": count("SELECT count(*) FROM actions")?,
    }))
}

/// The WHERE clause and its values for a feed, a category or everything.
fn scope(a: &Value) -> (String, Vec<String>) {
    if let Some(feed) = a["feed"].as_str() {
        ("a.feed = ?".into(), vec![feed.into()])
    } else if let Some(category) = a["category"].as_str() {
        (
            "a.feed IN (SELECT id FROM feeds WHERE category = ?)".into(),
            vec![category.into()],
        )
    } else {
        ("1".into(), vec![])
    }
}

pub fn articles(a: &Value) -> Result<Value> {
    let (mut filter, mut values) = scope(a);
    match a["show"].as_str() {
        Some("unread") => filter += " AND NOT a.read",
        Some("starred") => filter += " AND a.starred",
        _ => {}
    }
    let query = db::fts_query(a["q"].as_str().unwrap_or(""));
    if !query.is_empty() {
        filter += " AND a.id IN (SELECT CAST(substr(doc, 2) AS INTEGER) FROM search WHERE search MATCH ? AND doc LIKE 'a%')";
        values.push(query);
    }
    if let (Some(published), Some(id)) = (a["before_published"].as_i64(), a["before_id"].as_i64()) {
        filter += " AND (a.published, a.id) < (CAST(? AS INTEGER), CAST(? AS INTEGER))";
        values.extend([published.to_string(), id.to_string()]);
    }
    let sql = format!(
        "SELECT a.id, a.title, a.author, a.published, a.read, a.starred, a.feed, coalesce(f.title, ''), substr(a.content, 1, 1500),
                substr(a.content, instr(a.content, '<img'), 8000), substr(coalesce(a.full, ''), instr(coalesce(a.full, ''), '<img'), 8000), a.url
         FROM articles a LEFT JOIN feeds f ON f.id = a.feed WHERE {filter}
         ORDER BY a.published DESC, a.id DESC LIMIT {}",
        a["limit"].as_i64().unwrap_or(100).clamp(1,500)
    );
    let db = db();
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(values), |r| {
            let url: String = r.get(11)?;
            // From the feed's text, or else from the full text fetched from the site.
            let thumb = [r.get::<_, String>(9)?, r.get::<_, String>(10)?]
                .iter()
                .map(|html| first_picture(html, &url))
                .find(|u| !u.is_empty())
                .unwrap_or_default();
            let excerpt: String = plain(&r.get::<_, String>(8)?).split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
            Ok(json!({
                "id": r.get::<_, i64>(0)?, "title": r.get::<_, String>(1)?, "author": r.get::<_, String>(2)?,
                "published": r.get::<_, i64>(3)?, "read": r.get::<_, bool>(4)?, "starred": r.get::<_, bool>(5)?,
                "feed": r.get::<_, String>(6)?, "feedTitle": r.get::<_, String>(7)?, "excerpt": excerpt,
                "thumb": thumb,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!(rows))
}

/// One article as reader blocks. `full` asks for the whole page's text,
/// fetched once and kept.
pub fn article(id: i64, full: bool) -> Result<Value> {
    let (title, author, url, published, content, stored, read, starred, feed, feed_title) = db().query_row(
        "SELECT a.title, a.author, a.url, a.published, a.content, a.full, a.read, a.starred, a.feed, coalesce(f.title, '')
         FROM articles a LEFT JOIN feeds f ON f.id = a.feed WHERE a.id = ?",
        [id],
        |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?, r.get::<_, bool>(6)?, r.get::<_, bool>(7)?, r.get::<_, String>(8)?, r.get::<_, String>(9)?))
        },
    )?;
    let mut error = None;
    let body = match (full, stored) {
        (true, Some(text)) => text,
        (true, None) => fetch_full(id, &url).unwrap_or_else(|e| {
            error = Some(format!("{e:#}"));
            content
        }),
        _ => content,
    };
    let chapter = html::parse(
        &body,
        &Resolve {
            image: &|src| net::join(&url, src).unwrap_or_else(|| src.to_string()),
            link: &|href| net::join(&url, href).filter(|u| u.starts_with("http")),
        },
    );
    Ok(json!({
        "id": id, "title": title, "author": author, "url": url, "published": published, "read": read, "starred": starred,
        "feed": feed, "feedTitle": feed_title, "chapter": chapter, "error": error,
    }))
}

fn set_tags(
    db: &rusqlite::Connection,
    ids: &[i64],
    read: Option<bool>,
    starred: Option<bool>,
) -> Result<()> {
    let mut set_read = db.prepare_cached("UPDATE articles SET read = ? WHERE id = ?")?;
    let mut set_star = db.prepare_cached("UPDATE articles SET starred = ? WHERE id = ?")?;
    let mut queue =
        db.prepare_cached("INSERT INTO actions(article, tag, set_) VALUES (?, ?, ?)")?;
    for id in ids {
        if let Some(read) = read {
            set_read.execute(params![read, id])?;
            queue.execute(params![id, READ, read])?;
        }
        if let Some(starred) = starred {
            set_star.execute(params![starred, id])?;
            queue.execute(params![id, STARRED, starred])?;
        }
    }
    Ok(())
}

pub fn mark(a: &Value) -> Result<Value> {
    let ids: Vec<i64> = a["ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_i64)
        .collect();
    let mut db = db();
    let tx = db.transaction()?;
    set_tags(&tx, &ids, a["read"].as_bool(), a["starred"].as_bool())?;
    tx.commit()?;
    Ok(json!({}))
}

/// Marks every unread article of a feed, a category or everything as read.
pub fn read_all(a: &Value) -> Result<Value> {
    let (filter, values) = scope(a);
    let mut db = db();
    let tx = db.transaction()?;
    let ids: Vec<i64> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT a.id FROM articles a WHERE NOT a.read AND {filter}"
        ))?;
        stmt.query_map(rusqlite::params_from_iter(values), |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    set_tags(&tx, &ids, Some(true), None)?;
    tx.commit()?;
    Ok(json!({ "count": ids.len() }))
}
