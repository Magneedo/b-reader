//! Subscribing, moving and leaving feeds, and lists of them from elsewhere.

use std::collections::HashSet;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, params};

use super::ask::{self, Web};
use super::conf::Val;
use super::fetch::{self, Which, note};
use super::parse::{self, Found, Item};
use super::store::{self, Category, Feed};
use super::{Rss, Site, User, escape, icons, plain, pure, scrape, share};
use crate::client::Reply;
use crate::dom::{self, Dom};
use crate::{time, util};

/// Addresses tried until one is a feed.
const TRIES: usize = 10;
/// Seconds that all of them may take together.
const PATIENCE: i64 = 45;
/// Articles taken from one file.
const ARTICLES: usize = 50_000;

/// A feed that somebody may want.
pub struct Look {
    /// Not stored yet.
    pub feed: Feed,
    pub found: Found,
    /// Name and address of others on the same page.
    pub others: Vec<(String, String)>,
}

/// Asks what is at an address: a feed, or a page that leads to some.
pub fn look(app: &Rss, user: &Arc<User>, text: &str) -> Result<Look> {
    let site = app.site(user.clone())?;
    let web = Web::new(app)?;
    let url = ask::address(text).context("This is not an address.")?;
    let mut feed = Feed { category: store::DEFAULT, priority: store::MAIN, ..Feed::default() };
    feed.attrs = Val::Map(vec![]);
    let reply = web.get(&feed, &url, ask::FEED)?;
    if let Some(found) = read(&mut feed, &reply, &site) {
        // Of a login in the address only the address knows.
        let login = !ask::login(&url).is_empty();
        feed.url = escape(&if login { url } else { reply.url.to_string() });
        return Ok(Look { feed, found, others: vec![] });
    }
    let until = time::now() + PATIENCE;
    let page = reply.text();
    let all = links(&dom::parse(&page), &reply);
    for (at, (_, url)) in all.iter().enumerate().take(TRIES) {
        if time::now() > until {
            break;
        }
        let Ok(reply) = web.get(&feed, url, ask::FEED) else { continue };
        if let Some(found) = read(&mut feed, &reply, &site) {
            feed.url = escape(&reply.url.to_string());
            // Only those that the page itself calls feeds.
            let others = all.iter().enumerate().filter(|(i, a)| *i != at && !a.0.is_empty());
            return Ok(Look { feed, found, others: others.map(|a| a.1.clone()).collect() });
        }
    }
    bail!("There is no feed at this address.")
}

/// Reads an answer as a feed and takes over what it says about itself.
fn read(feed: &mut Feed, reply: &Reply, site: &Site) -> Option<Found> {
    let text = reply.text();
    let found = if text.trim_start().starts_with('{') {
        feed.kind = 25;
        scrape::feed(feed, reply, &site.zone).ok()?
    } else {
        feed.kind = 0;
        parse::feed(&text, &reply.url.to_string(), &site.zone)?
    };
    feed.name = found.title.clone();
    feed.site = if store::web(&found.site) { found.site.clone() } else { String::new() };
    feed.about = found.about.clone();
    Some(found)
}

/// Where a page's feeds may be, the likeliest first. Those that are only
/// guessed from an address have no name.
fn links(dom: &Dom, reply: &Reply) -> Vec<(String, String)> {
    const KINDS: [&str; 6] = [
        "application/rss+xml",
        "application/atom+xml",
        "application/feed+json",
        "application/rdf+xml",
        "application/xml",
        "text/xml",
    ];
    let base = reply.url.join(dom.value(0, "base[href]", "href").trim()).unwrap_or(reply.url.clone());
    let mut all: [Vec<(String, String)>; 5] = Default::default();
    let mut known = HashSet::from([reply.url.to_string()]);
    for i in dom.descendants(0).filter(|i| matches!(dom.name(*i), "link" | "a" | "area")) {
        let Some(url) = dom.attr(i, "href").and_then(|h| base.join(h.trim()).ok()) else { continue };
        let rel = dom.attr(i, "rel").unwrap_or("").to_ascii_lowercase();
        let rel = |word: &str| rel.split_ascii_whitespace().any(|w| w == word);
        let kind = dom.attr(i, "type").unwrap_or("").to_ascii_lowercase();
        let (path, address) = (url.path.to_ascii_lowercase(), url.to_string().to_ascii_lowercase());
        let near = url.host == reply.url.host;
        let place = if rel("feed") || rel("alternate") && KINDS.contains(&kind.trim()) {
            0
        } else if dom.name(i) == "link" {
            continue;
        } else if [".rss", ".rdf", ".atom", ".xml"].iter().any(|e| path.ends_with(e)) {
            if near { 1 } else { 3 }
        } else if ["feed", "rss", "rdf", "atom", "xml"].iter().any(|w| address.contains(w)) {
            if near { 2 } else { 4 }
        } else {
            continue;
        };
        if all[place].len() < TRIES * 2 && known.insert(url.to_string()) {
            let name = dom.attr(i, "title").map_or_else(|| dom.text(i), str::to_string);
            let name = util::cut(&util::squeeze(&name), 80);
            let name = if name.is_empty() { url.to_string() } else { name };
            all[place].push((if place == 0 { name } else { String::new() }, url.to_string()));
        }
    }
    all.concat()
}

fn most(site: &Site, name: &str) -> i64 {
    site.system.get("limits").get(name).int().filter(|n| *n > 0).unwrap_or(i64::MAX)
}

/// Stores a new feed and gets its articles.
pub fn subscribe(app: &Rss, user: &Arc<User>, mut feed: Feed) -> Result<i64> {
    let site = app.site(user.clone())?;
    {
        let db = user.db();
        if store::feed_by_url(&db, &feed.url)?.is_some() {
            bail!("You have this feed already.");
        }
        if store::number(&db, "SELECT count(*) FROM feed", [])? >= most(&site, "max_feeds") {
            bail!("There is no room for another feed.");
        }
        store::save_feed(&db, &mut feed)?;
    }
    fetch::refresh(app, user, Which::Feed(feed.id))?;
    Ok(feed.id)
}

/// Leaves a feed; its articles, its picture and the searches in it go too.
pub fn unsubscribe(app: &Rss, user: &User, id: i64) -> Result<bool> {
    let Some(feed) = store::feed_by_id(&user.db(), id)? else { return Ok(false) };
    let name = icons::icon(user, &feed, &*app.system()?);
    store::delete_feed(&user.db(), id)?;
    for end in ["ico", "txt"] {
        _ = std::fs::remove_file(app.data.join("favicons").join(format!("{name}.{end}")));
    }
    let code = format!("f_{id}");
    without_searches(user, &code)?;
    Ok(true)
}

/// Drops saved searches in a feed or category that is gone.
pub fn without_searches(user: &User, code: &str) -> Result<()> {
    if user.conf()?.get("queries").items().all(|q| q.get("get").str() != code) {
        return Ok(());
    }
    user.change(|conf| {
        let left = conf.get("queries").items().filter(|q| q.get("get").str() != code);
        *conf.at("queries") = Val::from(left.cloned().collect::<Vec<_>>());
    })
}

/// The number of a category by its (escaped) name, made when it is new. None
/// when that cannot be.
pub fn category(db: &Connection, site: &Site, name: &str) -> Result<Option<i64>> {
    let name = name.trim();
    if name.is_empty() || name == store::DEFAULT_NAME {
        return Ok(Some(store::DEFAULT));
    }
    if let Some(known) = store::category_by_name(db, store::head(name, 191))? {
        return Ok(Some(known.id));
    }
    if store::number(db, "SELECT count(*) FROM category", [])? >= most(site, "max_categories") {
        return Ok(None);
    }
    let mut new = Category { name: name.to_string(), ..Category::default() };
    Ok(store::save_category(db, &mut new)?.then_some(new.id))
}

/// How often a feed is asked once it is silent or speaks again.
pub fn pause(ttl: i64, usual: i64, silent: bool) -> i64 {
    match (silent, ttl.abs()) {
        (true, 0) => -usual.max(1),
        (true, n) => -n,
        (false, n) if ttl < 0 && n == usual => 0,
        (false, n) => n,
    }
}

// ---------------------------------------------------------- lists of feeds

/// What an OPML file holds: names of categories, a list elsewhere that one
/// follows, and the feeds. `mine` says that it is the owner's own file, which
/// may also say how to fetch.
fn outlines(text: &str, mine: bool) -> Option<Vec<(String, String, Vec<Feed>)>> {
    let dom = dom::parse_mixed(text);
    let body = dom.find(0, "body").filter(|_| dom.find(0, "opml").is_some())?;
    let mut all: Vec<(String, String, Vec<Feed>)> = vec![];
    for i in dom.descendants(body).filter(|i| dom.name(*i) == "outline") {
        let get = |i: u32, name: &str| said(&dom, i, name).map(str::trim).filter(|v| !v.is_empty());
        let name = |i: u32| get(i, "text").or(get(i, "title")).unwrap_or("").to_string();
        let url = get(i, "xmlUrl");
        let folder = match url {
            // Inside another one, or else what it says of itself.
            Some(_) => {
                let up = std::iter::successors(Some(dom.node(i).parent), |i| Some(dom.node(*i).parent));
                let up = up.take_while(|i| *i != body).find(|i| !name(*i).is_empty()).map(name);
                up.or(get(i, "category").map(|c| c.trim_matches('/').to_string())).unwrap_or_default()
            }
            None => name(i),
        };
        let folder = escape(&folder);
        let at = all.iter().position(|a| a.0 == folder).unwrap_or_else(|| {
            all.push((folder, String::new(), vec![]));
            all.len() - 1
        });
        match url {
            Some(url) => all[at].2.extend(feed(&dom, i, url, mine)),
            None => all[at].1 = ours(&dom, i, "opmlUrl").filter(|_| mine).unwrap_or("").to_string(),
        }
    }
    Some(all)
}

/// An attribute, however its name is written.
fn said<'a>(dom: &'a Dom, i: u32, name: &str) -> Option<&'a str> {
    let mut all = dom.attrs(i).iter();
    all.find(|a| a.0.eq_ignore_ascii_case(name)).map(|a| &*a.1)
}

/// An attribute of our own, whatever a program calls their space.
fn ours<'a>(dom: &'a Dom, i: u32, name: &str) -> Option<&'a str> {
    let mut all = dom.attrs(i).iter();
    let same = |given: &str| given.split_once(':').is_some_and(|g| g.1.eq_ignore_ascii_case(name));
    all.find(|a| same(&a.0)).map(|a| &*a.1).filter(|v| !v.is_empty())
}

fn feed(dom: &Dom, i: u32, url: &str, mine: bool) -> Option<Feed> {
    let raw = |name: &str| said(dom, i, name);
    let get = |name: &str| raw(name).map(str::trim).unwrap_or("");
    let own = |name: &str| ours(dom, i, name);
    let lines = |text: &str| Val::from(text.lines().map(Val::from).collect::<Vec<_>>());
    let named =
        |list: &[(i64, &str)], name: &str| list.iter().find(|p| p.1.eq_ignore_ascii_case(name)).map(|p| p.0);
    let kind = named(&share::KINDS, get("type")).or((get("type") == "JSON+DotPath").then_some(30));
    let mut feed = Feed {
        url: escape(&ask::address(url)?),
        kind: kind.unwrap_or(0),
        category: store::DEFAULT,
        name: escape(if raw("text").is_some() { get("text") } else { get("title") }),
        site: escape(get("htmlUrl")),
        about: pure::pure(&escape(get("description")), ""),
        priority: named(&share::PRIORITIES, own("priority").unwrap_or("main")).unwrap_or(store::MAIN),
        path: escape(own("cssFullContent").unwrap_or("")),
        ttl: own("ttl")
            .and_then(|n| n.trim().parse().ok())
            .map_or(0, |n: i64| n.clamp(-100_000_000, 100_000_000)),
        attrs: Val::Map(vec![]),
        ..Feed::default()
    };
    let criterion = own("unicityCriteria").filter(|c| *c != "id" && (2..=64).contains(&c.len()));
    let criterion = criterion.filter(|c| c.bytes().all(|b| b.is_ascii_lowercase() || b":_-".contains(&b)));
    feed.attrs.put("unicityCriteria", criterion);
    if own("unicityCriteriaForced").is_some_and(|v| v == "true" || v == "1") {
        feed.attrs.put("unicityCriteriaForced", true);
    }
    feed.attrs.put("path_entries_conditions", own("cssFullContentConditions").map(lines));
    feed.attrs.put("path_entries_filter", own("cssContentFilter").or(own("cssFullContentFilter")));
    if let Some(text) = own("filtersActionRead") {
        filter(&mut feed.attrs, "read", text);
    }
    for (start, to) in [("xPath", "xpath"), ("json", "json_dotnotation")] {
        let mut set = Val::Map(vec![]);
        for field in share::FIELDS {
            set.put(field, own(&format!("{start}{}{}", field[..1].to_uppercase(), &field[1..])));
        }
        if !set.map().is_empty() {
            feed.attrs.put(to, set);
        }
    }
    feed.attrs.put("xPathToJson", own("xPathToJson"));
    let mut curl = Val::Map(vec![]);
    for (name, number) in share::CURL.iter().filter(|_| mine) {
        let Some(text) = own(&format!("CURLOPT_{name}")) else { continue };
        curl.put(
            number,
            match *name {
                "COOKIEFILE" => Val::from(""),
                "FOLLOWLOCATION" | "POST" => Val::from(!matches!(text, "0" | "false")),
                "MAXREDIRS" | "PROXYTYPE" => Val::from(text.trim().parse::<i64>().ok()?),
                "HTTPHEADER" => lines(text),
                _ => Val::from(text),
            },
        );
    }
    if !curl.map().is_empty() {
        feed.attrs.put("curl_params", curl);
    }
    Some(feed)
}

/// Sets the searches that make an action happen, one per line, and leaves the
/// other actions as they are.
pub fn filter(attrs: &mut Val, action: &str, text: &str) {
    let mut all: Vec<Val> = attrs.get("filters").items().cloned().collect();
    for one in &mut all {
        let left: Vec<Val> = one.get("actions").items().filter(|a| a.str() != action).cloned().collect();
        *one.at("actions") = Val::from(left);
    }
    for search in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match all.iter_mut().find(|f| f.get("search").str() == search) {
            Some(one) => {
                let mut actions: Vec<Val> = one.get("actions").items().cloned().collect();
                actions.push(action.into());
                *one.at("actions") = Val::from(actions);
            }
            None => all.push(Val::from([
                ("search", search.into()),
                ("actions", Val::from(vec![Val::from(action)])),
            ])),
        }
    }
    all.retain(|f| !f.get("actions").map().is_empty());
    attrs.put("filters", Some(all).filter(|a| !a.is_empty()));
}

/// Takes over a list of feeds. Gives how many are new; None when it is no list.
pub fn import(app: &Rss, user: &Arc<User>, text: &str) -> Result<Option<usize>> {
    let site = app.site(user.clone())?;
    let Some(list) = outlines(text, true) else { return Ok(None) };
    let db = user.db();
    let all = db.unchecked_transaction()?;
    let count = store::number(&db, "SELECT count(*) FROM feed", [])?;
    let last = "SELECT max(json_extract(attributes,'$.position')) FROM category WHERE json_valid(attributes)";
    let mut last = store::number(&db, last, []).unwrap_or(-1);
    let mut new = 0;
    for (name, follows, feeds) in list {
        if feeds.is_empty() && follows.is_empty() {
            continue;
        }
        let known = store::category_by_name(&db, &name)?.is_some();
        let folder = category(&db, &site, &name)?.unwrap_or(store::DEFAULT);
        if !known && folder != store::DEFAULT {
            last += 1;
            let made = store::categories(&db)?.into_iter().find(|c| c.id == folder);
            if let Some(mut made) = made {
                made.attrs.put("position", last);
                if let Some(url) = ask::address(&follows).filter(|_| !follows.is_empty()) {
                    made.kind = 2;
                    made.attrs.put("opml_url", url);
                }
                store::save_category(&db, &mut made)?;
            }
        }
        for feed in feeds {
            if count + new as i64 >= most(&site, "max_feeds") {
                note(&site, "warning", "there is no room for more feeds");
                break;
            }
            new += add(&db, Feed { category: folder, ..feed })? as usize;
        }
    }
    all.commit()?;
    Ok(Some(new))
}

/// Stores a feed from a list. One that is there gets what the list says and is
/// asked again if it was silent. True when it is new.
fn add(db: &Connection, mut feed: Feed) -> Result<bool> {
    let Some(mut old) = store::feed_by_url(db, &feed.url)? else {
        store::save_feed(db, &mut feed)?;
        return Ok(true);
    };
    for (key, value) in feed.attrs.map() {
        old.attrs.put(key, value.clone());
    }
    let ttl = old.ttl.abs();
    let mut old = Feed {
        url: old.url,
        id: old.id,
        category: old.category,
        priority: old.priority,
        auth: old.auth,
        attrs: old.attrs,
        ttl,
        ..feed
    };
    store::save_feed(db, &mut old)?;
    Ok(false)
}

/// Brings the categories up to date whose feeds come from a list elsewhere.
pub fn follow(app: &Rss, user: &Arc<User>, only: Option<i64>) -> Result<()> {
    let site = app.site(user.clone())?;
    let every = site.conf.get("dynamic_opml_ttl_default").int().unwrap_or(43_200).max(300);
    let all = store::tree(&user.db())?;
    for folder in all.into_iter().filter(|c| c.kind == 2) {
        let due = folder.updated.max(folder.error) < time::now() - every;
        if only.map_or(!due, |id| id != folder.id) {
            continue;
        }
        let done = one_list(app, user, &site, &folder);
        let (column, now) = (if done.is_ok() { "error=0,lastUpdate" } else { "error" }, time::now());
        user.db().execute(&format!("UPDATE category SET {column}=? WHERE id=?"), [now, folder.id])?;
        if let Err(e) = done {
            note(&site, "warning", &format!("the list of a category cannot be read: {e:#}"));
            if only.is_some() {
                return Err(e);
            }
        }
    }
    Ok(())
}

fn one_list(app: &Rss, user: &Arc<User>, site: &Site, folder: &Category) -> Result<()> {
    let url = folder.attrs.get("opml_url").str();
    let how = Feed { attrs: folder.attrs.clone(), ..Feed::default() };
    let reply = Web::new(app)?.get(&how, url, ask::LIST)?;
    let list = outlines(&reply.text(), false).context("this is no list of feeds")?;
    let list: Vec<Feed> = list.into_iter().flat_map(|l| l.2).collect();
    let usual = site.conf.get("ttl_default").int().unwrap_or(3600);
    let there: HashSet<&str> = list.iter().map(|f| &*f.url).collect();
    let db = user.db();
    let all = db.unchecked_transaction()?;
    let mut count = store::number(&db, "SELECT count(*) FROM feed", [])?;
    let ttl = |id: i64, ttl: i64| db.execute("UPDATE feed SET ttl=? WHERE id=?", [ttl, id]);
    for feed in &folder.feeds {
        let silent = !there.contains(&*feed.url);
        if silent != (feed.ttl < 0) {
            ttl(feed.id, pause(feed.ttl, usual, silent))?;
        }
    }
    for mut feed in list {
        if count >= most(site, "max_feeds") {
            break;
        }
        if store::feed_by_url(&db, &feed.url)?.is_none() {
            feed.category = folder.id;
            store::save_feed(&db, &mut feed)?;
            count += 1;
        }
    }
    Ok(all.commit()?)
}

// -------------------------------------------------------- articles from files

/// Takes over articles in Google's JSON, as readers export them. Those of
/// feeds that are not there bring their feeds along. Gives how many are new;
/// None when it is something else.
pub fn articles(app: &Rss, user: &Arc<User>, text: &str, starred: bool) -> Result<Option<usize>> {
    let site = app.site(user.clone())?;
    let Some(json) = Val::from_json(text.trim_start_matches('\u{feff}').trim()) else { return Ok(None) };
    let items = if json.get("items").is_null() { &json } else { json.get("items") };
    if !matches!(json, Val::Map(_)) {
        return Ok(None);
    }
    let db = user.db();
    let all = db.unchecked_transaction()?;
    let top = store::number(&db, "SELECT max(id) FROM entry", [])?;
    let mut feeds = std::collections::HashMap::new();
    let (mut news, now) = (vec![], time::now());
    for item in items.items().take(ARTICLES) {
        let get = |name: &str| item.get(name).str();
        let guid = [get("guid"), get("id")].into_iter().find(|g| !g.is_empty());
        let Some(guid) = guid else { continue };
        let from = item.get("origin");
        let stream = from.get("streamId").str().strip_prefix("feed/").unwrap_or("");
        let given = [from.get("feedUrl").str(), stream, from.get("htmlUrl").str()];
        let given = given.into_iter().find(|u| store::web(u)).unwrap_or("http://import.localhost/import.xml");
        let feed = match feeds.get(given) {
            Some(id) => *id,
            None => {
                let id = home(&db, &site, given, from)?;
                feeds.insert(given.to_string(), id);
                id
            }
        };
        let Some(feed) = feed else { continue };
        let link = ["canonical", "alternate"].iter().find_map(|n| {
            let first = item.get(n).items().next()?;
            let link = if first.is_null() { "" } else { first.get("href").str() };
            Some(link).filter(|l| !l.is_empty())
        });
        let link = link.unwrap_or(guid);
        let body = ["content", "summary"].iter().map(|n| match item.get(n) {
            Val::Str(text) => text.as_str(),
            other => other.get("content").str(),
        });
        let body = body.into_iter().find(|b| !b.is_empty()).unwrap_or("");
        let (mut read, mut star, mut names, mut tags) = (false, false, vec![], vec![]);
        for word in item.get("categories").items().map(Val::str) {
            let state = word.strip_prefix("user/").and_then(|w| w.split_once('/')).map(|w| w.1);
            match state {
                Some("state/com.google/starred") => star = true,
                Some("state/com.google/read") => read = true,
                Some(s) if s.starts_with("label/") => names.push(s[6..].to_string()),
                Some(_) => {}
                None => tags.push(escape(word)),
            }
        }
        // A list of starred articles has those with labels too.
        star |= starred && names.is_empty();
        let published = item.get("published");
        let date =
            ["timestampUsec", "crawlTimeMsec"].iter().find_map(|n| item.get(n).text().parse::<i64>().ok());
        let date = published.int().or(time::parse(published.str())).or(date);
        // In seconds, thousandths or millionths.
        let date =
            std::iter::successors(date, |d| Some(d / 1000)).find(|d| *d < 100_000_000_000).unwrap_or(now);
        let base = if store::web(link) { link } else { given };
        let mut one = Item {
            link: escape(&pure::whole(link, given).filter(|_| store::web(link)).unwrap_or_default()),
            title: escape(&plain(get("title"))),
            content: pure::pure(body, base),
            author: parse::author(&escape(&plain(&match item.get("author") {
                Val::Str(name) => name.clone(),
                other => other.get("name").text(),
            }))),
            tags: parse::tags(&tags),
            ..Item::default()
        };
        let guid = store::head(guid.trim(), 767).to_string();
        let hash = util::unhex(&one.hash());
        one.title = store::titled(&one.title, &guid, &one.content);
        let sql = "INSERT OR IGNORE INTO entry(id,guid,title,author,content,link,date,lastSeen,hash,is_read,\
            is_favorite,id_feed,tags,attributes) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,'[]')";
        // Older than all others: they are nothing new.
        let id = -(news.len() as i64);
        let args = params![
            id,
            guid,
            one.title,
            one.author,
            one.content,
            one.link,
            date,
            now,
            hash,
            read,
            star,
            feed,
            one.tags
        ];
        if db
            .prepare_cached("SELECT id FROM entry WHERE id_feed=? AND guid=?")?
            .exists(params![feed, guid])?
        {
            if star {
                let sql = "UPDATE entry SET is_favorite=1 WHERE id_feed=? AND guid=? AND is_favorite=0";
                db.execute(sql, params![feed, guid])?;
            }
            continue;
        }
        db.prepare_cached(sql)?.execute(args)?;
        news.push((date, id, names));
    }
    // They get their numbers by date, after what is there.
    news.sort_by_key(|n| n.0);
    let base = (time::micros() as i64 - news.len() as i64).max(top + 1);
    for (n, (_, id, names)) in news.iter().enumerate() {
        let new = base + n as i64;
        db.prepare_cached("UPDATE entry SET id=? WHERE id=?")?.execute([new, *id])?;
        for name in names {
            let name = escape(name);
            let label = store::label_by_name(&db, &name)?
                .map_or_else(|| store::make_label(&db, &name), |l| Ok(Some(l)))?;
            if let Some(label) = label {
                store::label_entries(&db, label, &[new], true)?;
            }
        }
    }
    store::recount(&db)?;
    all.commit()?;
    Ok(Some(news.len()))
}

/// The feed that imported articles belong to, made when it is missing.
fn home(db: &Connection, site: &Site, url: &str, from: &Val) -> Result<Option<i64>> {
    let Some(url) = ask::address(url).map(|u| escape(&u)) else { return Ok(None) };
    if let Some(known) = store::feed_by_url(db, &url)? {
        return Ok(Some(known.id));
    }
    if store::number(db, "SELECT count(*) FROM feed", [])? >= most(site, "max_feeds") {
        return Ok(None);
    }
    let folder = category(db, site, &escape(from.get("category").str()))?.unwrap_or(store::DEFAULT);
    let name = from.get("title").str().trim();
    let nowhere = plain(&url).contains("://import.localhost/");
    let mut feed = Feed {
        url,
        category: folder,
        name: escape(if name.is_empty() { "Import" } else { name }),
        site: escape(from.get("htmlUrl").str()),
        priority: store::MAIN,
        ttl: if nowhere { pause(0, site.conf.get("ttl_default").int().unwrap_or(3600), true) } else { 0 },
        ..Feed::default()
    };
    store::save_feed(db, &mut feed)?;
    Ok(Some(feed.id))
}
