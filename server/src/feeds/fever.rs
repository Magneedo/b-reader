//! The Fever interface, for apps that do not speak Google Reader.

use std::sync::Arc;

use anyhow::{Result, bail};
use rusqlite::Connection;

use super::conf::Val;
use super::greader::{guarded, refusal, wide};
use super::store::{self, Of, Pick};
use super::{Args, Rss, User, plain};
use crate::http::{Req, Res, Status};
use crate::{add, time, util};

/// Articles in one answer.
const PAGE: i64 = 50;

pub fn serve(app: &Rss, req: &mut Req) -> Result<Res> {
    let res = answer(app, req)
        .map(|json| Res::new(200, "application/json; charset=UTF-8", ascii(&json).into_bytes()));
    Ok(guarded(res.unwrap_or_else(|e| refusal(&e))))
}

/// Writes JSON the way PHP does unless told otherwise. Letters and slashes only
/// stand inside of strings.
fn ascii(json: &str) -> String {
    let mut out = String::with_capacity(json.len() + json.len() / 8);
    for c in json.chars() {
        match c {
            '/' => out.push_str("\\/"),
            c if c.is_ascii() => out.push(c),
            c => c.encode_utf16(&mut [0; 2]).iter().for_each(|u| add!(out, "\\u{u:04x}")),
        }
    }
    out
}

fn answer(app: &Rss, req: &mut Req) -> Result<String> {
    if !app.system()?.get("api_enabled").yes() {
        bail!(Status(503));
    }
    let form = Args(if req.is_post() { req.form(1 << 20, &app.data)?.fields } else { vec![] });
    let args = Args(req.args());
    let get = |name: &str| form.find(name).or_else(|| args.find(name));
    if get("refresh").is_some() {
        bail!(Status(501));
    }
    let mut out = Val::from([("api_version", 4.into()), ("auth", 0.into())]);
    let Some(user) = user(app, req, &form.get("api_key").to_lowercase())? else { return Ok(out.json()) };
    let db = user.db();
    out.put("auth", 1);
    let oldest = "SELECT lastUpdate FROM feed ORDER BY max(error,lastUpdate) LIMIT 1";
    out.put("last_refreshed_on_time", store::number(&db, oldest, [])?);
    let mut feeds = store::feeds(&db)?;
    feeds.retain(|f| f.priority > store::HIDDEN);
    feeds.sort_by(|a, b| a.name.cmp(&b.name));

    let mut groups: Vec<(i64, Vec<i64>)> = vec![];
    for feed in &feeds {
        match groups.iter_mut().find(|g| g.0 == feed.category) {
            Some(group) => group.1.push(feed.id),
            None => groups.push((feed.category, vec![feed.id])),
        }
    }
    let group =
        |g: &(i64, Vec<i64>)| Val::from([("group_id", g.0.into()), ("feed_ids", store::list(&g.1).into())]);
    let members: Vec<Val> = groups.iter().map(group).collect();
    if get("groups").is_some() {
        let mut all = store::categories(&db)?;
        all.sort_by(|a, b| a.name.cmp(&b.name));
        let one =
            |c: &store::Category| Val::from([("id", c.id.into()), ("title", wide(&c.name, true).into())]);
        out.put("groups", all.iter().map(one).collect::<Vec<_>>());
        out.put("feeds_groups", members.clone());
    }
    if get("feeds").is_some() {
        let one = |f: &store::Feed| {
            Val::from([
                ("id", f.id.into()),
                ("favicon_id", f.id.into()),
                ("title", wide(f.title(), true).into()),
                ("url", plain(&f.url).into()),
                ("site_url", plain(&f.site).into()),
                ("is_spark", 0.into()),
                ("last_updated_on_time", f.updated.into()),
            ])
        };
        out.put("feeds", feeds.iter().map(one).collect::<Vec<_>>());
        out.put("feeds_groups", members);
    }
    if get("favicons").is_some() {
        let system = app.system()?;
        let mut all = vec![];
        for feed in &feeds {
            let file = app.data.join("favicons").join(super::icons::icon(&user, feed, &system) + ".ico");
            if let Ok(data) = std::fs::read(file) {
                let data = format!(
                    "{};base64,{}",
                    super::icons::picture(&data).unwrap_or("image/x-icon"),
                    util::b64(&data)
                );
                all.push(Val::from([("id", feed.id.into()), ("data", data.into())]));
            }
        }
        out.put("favicons", all);
    }
    let numbers = |name: &str| -> Option<Vec<i64>> {
        Some(get(name)?.split(',').filter_map(|n| n.parse().ok()).collect())
    };
    if get("items").is_some() {
        out.put("total_items", store::number(&db, "SELECT count(*) FROM entry", [])?);
        let mut only = numbers("feed_ids").unwrap_or_default();
        if let (None, Some(wanted)) = (get("feed_ids"), numbers("group_ids")) {
            only = groups.into_iter().filter(|g| wanted.contains(&g.0)).flat_map(|g| g.1).collect();
        }
        out.put("items", items(&db, &feeds, &only, get("max_id"), numbers("with_ids"), get("since_id"))?);
    }
    if get("links").is_some() {
        out.put("links", Vec::<Val>::new());
    }
    let mut unread = get("unread_item_ids").is_some();
    let mut saved = get("saved_item_ids").is_some();
    if let (Some(mark), Some(way)) = (get("mark"), get("as")) {
        let id = get("id").and_then(|id| id.parse::<i64>().ok());
        let ids = id.map(|id| vec![id]).or_else(|| numbers("with_ids")).unwrap_or_default();
        let before = get("before").and_then(|b| b.parse::<i64>().ok()).filter(|b| *b > 0);
        match (mark.to_ascii_lowercase().as_str(), way) {
            ("item", "read" | "unread") => _ = store::mark_read(&db, &ids, way == "read")?,
            ("item", "saved" | "unsaved") => store::mark_star(&db, &ids, way == "saved")?,
            ("feed" | "group", "read") => {
                let (of, below) = match (mark, id.unwrap_or(0)) {
                    ("feed", id) => (Of::Feed(id), i64::MAX),
                    (_, 0) => (Of::Every, i64::MAX),
                    (_, id) => (Of::Category(id), store::IMPORTANT),
                };
                let max = before.map_or(time::micros() as i64, |b| b.saturating_mul(1_000_000));
                Pick { of, max, ..Pick::default() }.mark(&db, true, below)?;
            }
            _ => {}
        }
        unread |= matches!(way, "read" | "unread");
        saved |= matches!(way, "saved" | "unsaved");
    }
    for (name, wanted, state) in
        [("unread_item_ids", unread, store::UNREAD), ("saved_item_ids", saved, store::STAR)]
    {
        if wanted {
            let ids = Pick { state, sort: ("id", true), ..Pick::default() }.ids(&db)?;
            out.put(name, store::list(&ids));
        }
    }
    Ok(out.json())
}

/// Whose key this is. A file under its name says so.
fn user(app: &Rss, req: &Req, key: &str) -> Result<Option<Arc<User>>> {
    if key.is_empty() || key.len() > 128 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let _turn = app.keeper.may_try(req.from())?;
    if let Ok(name) = std::fs::read_to_string(app.fever_key(key)?)
        && let Some(user) = app.user(name.trim())?
    {
        let conf = user.conf()?;
        if conf.get("enabled").yes() && util::same(conf.get("feverKey").str(), key) {
            return Ok(Some(user));
        }
    }
    app.keeper.refused(req.from());
    Ok(None)
}

/// At most fifty articles: before a number, after a number or these.
fn items(
    db: &Connection,
    feeds: &[store::Feed],
    only: &[i64],
    before: Option<&str>,
    these: Option<Vec<i64>>,
    after: Option<&str>,
) -> Result<Vec<Val>> {
    let number = |n: Option<&str>| n.and_then(|n| n.parse::<i64>().ok());
    let mut parts = vec![];
    let mut order = "";
    if let Some(ids) = these.filter(|ids| before.is_none() && !ids.is_empty()) {
        parts.push(format!("id IN ({})", store::list(&ids)));
    } else if let Some(id) = number(before) {
        parts.push(format!("id<{id}"));
        order = " DESC";
    } else if let Some(id) = number(after).filter(|_| before.is_none()) {
        parts.push(format!("id>{id}"));
    }
    if !only.is_empty() {
        parts.push(format!("id_feed IN ({})", store::list(only)));
    }
    let only = if parts.is_empty() { "1".to_string() } else { parts.join(" AND ") };
    let mut stm =
        db.prepare(&format!("SELECT id FROM entry WHERE {only} ORDER BY id{order} LIMIT {PAGE}"))?;
    let ids = stm.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<i64>>>()?;
    let mut out = vec![];
    for e in store::entries(db, &ids, "content")? {
        let feed = feeds.iter().find(|f| f.id == e.feed);
        let bare = feed.is_some_and(|f| f.attrs.get("display_enclosures").bool() == Some(false));
        out.push(Val::from([
            ("id", e.id.to_string().into()),
            ("feed_id", e.feed.into()),
            ("title", wide(&e.title(), false).into()),
            ("author", wide(&e.authors().join("; "), false).into()),
            ("html", if bare { e.content.clone() } else { e.full() }.into()),
            ("url", plain(e.link()).into()),
            ("is_saved", (e.star as i64).into()),
            ("is_read", (e.read as i64).into()),
            ("created_on_time", e.date.into()),
        ]));
    }
    Ok(out)
}
