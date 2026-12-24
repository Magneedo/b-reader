//! Fetches feeds: asks for what is due, stores what is new or changed, follows
//! the reader's rules and throws old articles away.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{IsTerminal, Read, Seek, SeekFrom, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, params, params_from_iter};

use super::ask::{self, Web};
use super::conf::Val;
use super::parse::{self, Found, Item};
use super::store::{self, Category, Feed, head};
use super::{Rss, Site, User, greader, icons, lock, manage, plain, query, scrape, share, view};
use crate::{clean, time, util};

/// Which feeds to fetch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Which {
    /// Those whose time has come.
    Due,
    All,
    Category(i64),
    Feed(i64),
}

#[derive(Default, Debug)]
pub struct Outcome {
    pub feeds: usize,
    pub failed: usize,
    pub new: usize,
    pub changed: usize,
}

/// What a refresh works with.
struct Run {
    site: Site,
    web: Web,
    db: Mutex<Connection>,
    /// What each server said last time, so that it can say "nothing new".
    told: Mutex<Val>,
    /// Numbers for new articles until they get their place.
    next: AtomicI64,
    done: Mutex<Done>,
}

#[derive(Default)]
struct Done {
    outcome: Outcome,
    /// Feeds that answered, and those of them with news.
    feeds: Vec<i64>,
    news: HashSet<i64>,
    /// Articles that changed.
    changed: Vec<i64>,
}

/// An article to store.
struct News {
    /// Its number, 0 when it is new.
    id: i64,
    guid: String,
    hash: String,
    item: Item,
    /// Only its form changed.
    quiet: bool,
}

/// Refreshes feeds of one user. None when that is going on already.
pub fn refresh(app: &Rss, user: &Arc<User>, which: Which) -> Result<Option<Outcome>> {
    let guard = File::options().create(true).append(true).open(user.dir.join("refresh.lock"))?;
    if guard.try_lock().is_err() {
        return Ok(None);
    }
    let db = store::open(&user.dir.join("db.sqlite"))?;
    let told = fs::read_to_string(user.dir.join(TOLD)).ok().and_then(|t| Val::from_json(&t));
    let next = store::number(&db, "SELECT max(id) FROM entrytmp", [])?.max(time::micros() as i64);
    let run = Run {
        site: app.site(user.clone())?,
        web: Web::new(app)?,
        told: Mutex::new(told.unwrap_or(Val::Map(vec![]))),
        next: AtomicI64::new(next + 1),
        done: Mutex::default(),
        db: Mutex::new(db),
    };
    // One host after the other, and each host one feed after the other.
    let mut hosts: Vec<(String, Vec<Feed>)> = vec![];
    for feed in run.wanted(which)? {
        let host = util::Url::parse(&plain(&feed.url)).map_or(String::new(), |u| u.host);
        match hosts.iter_mut().find(|h| h.0 == host) {
            Some((_, feeds)) => feeds.push(feed),
            None => hosts.push((host, vec![feed])),
        }
    }
    let at = AtomicUsize::new(0);
    let work = || {
        while let Some((_, feeds)) = hosts.get(at.fetch_add(1, Relaxed)) {
            feeds.iter().for_each(|f| run.one(app, f));
        }
    };
    // Nobody waits for the regular round.
    let threads = match which {
        Which::Due => 1,
        _ => run.site.system.get("nb_parallel_refresh").int().unwrap_or(10).clamp(1, 20) as usize,
    };
    std::thread::scope(|scope| {
        for _ in 1..threads.min(hosts.len()) {
            let _ = std::thread::Builder::new().stack_size(1 << 20).spawn_scoped(scope, work);
        }
        work();
    });
    run.settle()?;
    let told = lock(&run.told).json();
    super::write(&user.dir.join(TOLD), told.as_bytes())?;
    Ok(Some(std::mem::take(&mut lock(&run.done).outcome)))
}

/// Looks every few minutes whose feeds are due. How often each one is asked is
/// in its settings: once an hour unless they say something else.
pub fn rounds(app: &Rss) {
    let mut pause = 60;
    loop {
        let (hurry, bell) = &app.hurry;
        let wait = std::time::Duration::from_secs(pause);
        let woken = bell.wait_timeout_while(lock(hurry), wait, |hurry| !*hurry);
        *woken.unwrap_or_else(PoisonError::into_inner).0 = false;
        pause = 300;
        let round = std::panic::AssertUnwindSafe(|| everybody(app));
        if !matches!(std::panic::catch_unwind(round), Ok(Ok(()))) {
            eprintln!("<4>a round of the feeds went wrong");
        }
    }
}

/// Starts the next round now.
pub fn soon(app: &Rss) {
    *lock(&app.hurry.0) = true;
    app.hurry.1.notify_one();
}

/// What the timer does: everybody's feeds whose time has come.
pub fn everybody(app: &Rss) -> Result<()> {
    let system = app.system()?;
    let idle = system.get("limits").get("max_inactivity").int().filter(|n| *n > 0);
    let mut failed = false;
    for name in app.names()? {
        let Some(user) = app.user(&name)? else { continue };
        // Settings are written when people come by.
        let last = super::conf::stamp(&user.dir.join("config.php")).0;
        let away = name != system.get("default_user").str() && idle.is_some_and(|n| last < time::now() - n);
        if away || !user.conf()?.get("enabled").yes() {
            continue;
        }
        if let Err(e) = manage::follow(app, &user, None) {
            eprintln!("<4>cannot follow the lists of a user: {e:#}");
        }
        match refresh(app, &user, Which::Due) {
            Ok(Some(o)) if std::io::stdout().is_terminal() => {
                println!(
                    "{name}: {} feeds, {} failed; {} new articles, {} changed",
                    o.feeds, o.failed, o.new, o.changed
                )
            }
            Ok(_) => {}
            Err(e) => {
                eprintln!("<3>cannot refresh the feeds of a user: {e:#}");
                failed = true;
            }
        }
    }
    if failed { bail!("not everything was refreshed") } else { Ok(()) }
}

/// Where the last answers of servers are kept.
const TOLD: &str = "fetched.json";

impl Run {
    fn wanted(&self, which: Which) -> Result<Vec<Feed>> {
        let usual = self.site.conf.get("ttl_default").int().unwrap_or(3600);
        let now = time::now();
        let last = |f: &Feed| f.updated.max(f.error);
        let mut all = store::feeds(&lock(&self.db))?;
        all.retain(|f| match which {
            Which::Feed(id) => f.id == id,
            _ if f.ttl < 0 => false,
            Which::Category(id) if f.category != id => false,
            Which::Due => {
                let pause = if f.ttl == 0 { usual } else { f.ttl };
                // Feeds that fail for long are asked less often.
                let failing = if f.updated > 0 { (f.error - f.updated) / 10 } else { 0 };
                last(f) + pause.max(failing.min(86_400)) < now + 60
            }
            _ => last(f) < now - 60,
        });
        all.sort_by_key(last);
        Ok(all)
    }

    /// Fetches one feed; whatever goes wrong is written down.
    fn one(&self, app: &Rss, feed: &Feed) {
        if self.web.wait(feed, &plain(&feed.url)) > 0 {
            return;
        }
        let result = catch_unwind(AssertUnwindSafe(|| self.fetch(feed)));
        let result = result.unwrap_or_else(|_| Err(anyhow!("the program made a mistake with it")));
        let why = result.as_ref().err().map(|e| format!("{e:#}"));
        if let Some(why) = &why {
            let url = greader::without_login(&plain(&feed.url));
            note(&self.site, "warning", &format!("{why} [{url}]"));
            let sql = "UPDATE feed SET error=? WHERE id=?";
            let _ = lock(&self.db).execute(sql, [time::now(), feed.id]);
        }
        self.tell(feed.id, "why", why.as_deref().unwrap_or(""));
        {
            let mut done = lock(&self.done);
            done.outcome.feeds += 1;
            done.outcome.failed += why.is_some() as usize;
        }
        if let Ok(feed) = result {
            let _ = catch_unwind(AssertUnwindSafe(|| icons::renew(app, &self.web, &self.site, &feed)));
        }
    }

    /// Remembers something about a feed until next time.
    fn tell(&self, feed: i64, name: &str, value: &str) {
        let mut told = lock(&self.told);
        let mut mine = told.get(&feed.to_string()).clone();
        if !matches!(mine, Val::Map(_)) {
            mine = Val::Map(vec![]);
        }
        mine.put(name, Some(value).filter(|v| !v.is_empty()).map(str::to_string));
        told.put(&feed.to_string(), mine);
    }

    fn fetch(&self, old: &Feed) -> Result<Feed> {
        let mut feed = old.clone();
        let told = lock(&self.told).get(&feed.id.to_string()).clone();
        let said = |name: &str| told.get(name).text();
        let key = settings(&feed);
        // Nothing is known about it yet, or it is known by other settings.
        let fresh = feed.updated == 0 || feed.attrs.get("clear_cache").yes();
        let same = !fresh && said("key") == key;
        let mut more = vec![];
        for (header, name) in [("If-None-Match", "etag"), ("If-Modified-Since", "modified")] {
            if same && !said(name).is_empty() {
                more.push((header, said(name)));
            }
        }
        let url = plain(&feed.url);
        let (address, forced) = url.strip_suffix(FORCED).map_or((&*url, ""), |u| (u, FORCED));
        let accept = match feed.kind {
            10 | 35 => ask::PAGE,
            15 => ask::XML,
            25 | 30 => ask::JSON,
            _ => ask::FEED,
        };
        let reply = self.web.ask(&feed, address, accept, more)?;
        let now = time::now();
        if reply.status == 304 && same {
            self.unchanged(&feed, now)?;
            return Ok(feed);
        }
        if reply.status == 410 {
            // It is gone for good, so nobody asks again.
            let usual = self.site.conf.get("ttl_default").int().unwrap_or(3600);
            let ttl = manage::pause(feed.ttl, usual, true);
            lock(&self.db).execute("UPDATE feed SET ttl=? WHERE id=?", [ttl, feed.id])?;
        }
        if !matches!(reply.status, 200 | 207..=299) {
            bail!("{}", ask::said(reply.status));
        }
        if reply.body.iter().all(u8::is_ascii_whitespace) {
            bail!("the answer is empty");
        }
        let hash = settled(&reply.body);
        let was =
            if told.get("key").is_null() { feed.attrs.get("SimplePieHash").text() } else { said("hash") };
        for (name, value) in [
            ("key", &*key),
            ("hash", &hash),
            ("etag", reply.header("etag").unwrap_or("")),
            ("modified", reply.header("last-modified").unwrap_or("")),
        ] {
            self.tell(feed.id, name, value);
        }
        let known = told.get("key").is_null() || said("key") == key;
        if !fresh && known && was == hash {
            self.unchanged(&feed, now)?;
            return Ok(feed);
        }
        let found = match feed.kind {
            10 | 15 | 25 | 30 | 35 => scrape::feed(&feed, &reply, &self.site.zone)?,
            _ => parse::feed(&reply.text(), &reply.url.to_string(), &self.site.zone)
                .context("this is not a feed")?,
        };
        feed.attrs.put("SimplePieHash", hash);
        if let Some(to) = &reply.moved {
            feed.url = super::escape(&format!("{to}{forced}"));
        }
        // Until the first run of this program is over, texts may differ in
        // form from how they were stored before.
        let result = self.store(old, feed, found, now, told.get("key").is_null());
        if result.is_err() {
            self.tell(old.id, "hash", "");
        }
        result
    }

    /// The feed says the same as last time.
    fn unchanged(&self, feed: &Feed, now: i64) -> Result<()> {
        let db = lock(&self.db);
        let all = db.unchecked_transaction()?;
        db.execute(
            "UPDATE entry SET lastSeen=?1 WHERE id_feed=?2 AND lastSeen>=(SELECT lastUpdate FROM feed WHERE id=?2)",
            [now, feed.id],
        )?;
        self.seen(&db, feed, now, false)?;
        Ok(all.commit()?)
    }

    /// What is done after every answer.
    fn seen(&self, db: &Connection, feed: &Feed, now: i64, empty: bool) -> Result<()> {
        db.execute("UPDATE feed SET lastUpdate=?,error=0 WHERE id=?", [now, feed.id])?;
        let gone = feed.attrs.get("read_upon_gone").bool();
        if gone.unwrap_or(self.site.conf.get("mark_when").get("gone").yes()) {
            let least = if empty { i64::MAX } else { now - 10 };
            let sql = "UPDATE entry SET is_read=1 WHERE id_feed=? AND is_read=0 AND lastSeen<?";
            db.execute(sql, [feed.id, least])?;
        }
        lock(&self.done).feeds.push(feed.id);
        Ok(())
    }

    fn store(&self, old: &Feed, mut feed: Feed, found: Found, now: i64, first: bool) -> Result<Feed> {
        let guids = known_by(&mut feed.attrs, &found.items);
        let mut seen = HashSet::new();
        // The last one in the feed is the oldest one.
        let all: Vec<(String, Item)> = guids.into_iter().zip(found.items).rev().collect();
        let all: Vec<(String, Item)> = all.into_iter().filter(|a| seen.insert(a.0.clone())).collect();
        let list = Val::from(all.iter().map(|a| Val::from(&*a.0)).collect::<Vec<_>>()).json();
        let mut known = HashMap::new();
        {
            let db = lock(&self.db);
            let sql = "SELECT guid,id,hex(hash) FROM entry WHERE id_feed=? AND guid IN (SELECT value FROM json_each(?))";
            let mut stm = db.prepare_cached(sql)?;
            let mut rows = stm.query(params![feed.id, list])?;
            while let Some(row) = rows.next()? {
                known.insert(store::text(row, 0), (store::int(row, 1), store::text(row, 2)));
            }
        }
        let empty = all.is_empty();
        let mut news = vec![];
        for (guid, mut item) in all {
            let hash = item.hash();
            item.title = store::titled(&item.title, &guid, &item.content);
            let id = match known.get(&guid) {
                Some((_, old)) if old.eq_ignore_ascii_case(&hash) => continue,
                Some((id, _)) => *id,
                None => 0,
            };
            let mut one = News { id, guid, hash, item, quiet: false };
            if id > 0 && first {
                let old = store::entries(&lock(&self.db), &[id], "content")?.pop();
                one.quiet = old.is_some_and(|o| alike(&o, &one.item));
            }
            if !one.quiet {
                let full = scrape::full(&self.web, &self.db, &feed, &mut one.item, &self.site);
                if let Err(e) = full {
                    note(&self.site, "warning", &format!("{e:#} [{}]", plain(&one.item.link)));
                }
            }
            news.push(one);
        }

        let db = lock(&self.db);
        let all = db.unchecked_transaction()?;
        // Somebody may have changed or deleted it meanwhile.
        let Some(mut current) = store::feed_by_id(&db, feed.id)?.filter(|f| f.url == old.url) else {
            return Ok(feed);
        };
        let again = feed.attrs.get("mark_updated_article_unread").bool();
        let again = again.unwrap_or(self.site.conf.get("mark_updated_article_unread").yes());
        let (mut new, mut changed) = (0, vec![]);
        for one in &news {
            let item = &one.item;
            let (title, author) = (head(&item.title, 8192), head(&item.author, 1024));
            let (link, tags) = (head(&item.link, 16_383), head(&item.tags, 2048));
            let date = if item.date > 1 { item.date } else { now };
            let hash = util::unhex(&one.hash);
            let attrs = item.attrs.json();
            if one.quiet {
                let plain = feed.path.is_empty() && feed.attrs.get("path_entries_filter").str().is_empty();
                let sql = "UPDATE entry SET hash=?,content=iif(?,?,content) WHERE id=?";
                db.prepare_cached(sql)?.execute(params![hash, plain, item.content, one.id])?;
            } else if one.id > 0 {
                let sql = "UPDATE entry SET title=?,author=?,content=?,link=?,date=?,lastModified=?,hash=?,\
                    is_read=iif(?,0,is_read),tags=?,attributes=? WHERE id=?";
                let args =
                    params![title, author, item.content, link, date, now, hash, again, tags, attrs, one.id];
                db.prepare_cached(sql)?.execute(args)?;
                changed.push(one.id);
            } else {
                let sql = "INSERT OR IGNORE INTO entrytmp(id,guid,title,author,content,link,date,lastSeen,hash,\
                    is_read,is_favorite,id_feed,tags,attributes) VALUES(?,?,?,?,?,?,?,?,?,0,0,?,?,?)";
                let id = self.next.fetch_add(1, Relaxed);
                let args = params![
                    id,
                    one.guid,
                    title,
                    author,
                    item.content,
                    link,
                    date,
                    now,
                    hash,
                    feed.id,
                    tags,
                    attrs
                ];
                new += db.prepare_cached(sql)?.execute(args)?;
            }
        }
        let sql = "UPDATE entry SET lastSeen=? WHERE id_feed=? AND guid IN (SELECT value FROM json_each(?))";
        db.prepare_cached(sql)?.execute(params![now, feed.id, list])?;

        // What the feed says about itself fills the gaps.
        for name in ["SimplePieHash", "unicityCriteria", "hasBadGuids"] {
            current.attrs.put(name, feed.attrs.get(name).clone());
        }
        let icon = Some(plain(&found.icon)).and_then(|i| ask::address(&i).filter(|_| !i.is_empty()));
        current.attrs.put("feedIconUrl", icon);
        if current.name.is_empty() {
            current.name = found.title;
        }
        if (current.site.is_empty() || current.site == old.url) && store::web(&found.site) {
            current.site = found.site;
        }
        if current.about.trim().is_empty() {
            current.about = found.about;
        }
        if feed.url != old.url && store::feed_by_url(&db, &feed.url)?.is_none() {
            let (from, to) = (greader::without_login(&plain(&old.url)), plain(&feed.url));
            note(&self.site, "notice", &format!("{from} moved for good to {to}"));
            current.url = feed.url;
            self.tell(current.id, "key", &settings(&current));
        }
        store::save_feed(&db, &mut current)?;
        self.seen(&db, &current, now, empty)?;
        all.commit()?;
        let mut done = lock(&self.done);
        if new > 0 || !changed.is_empty() {
            done.news.insert(current.id);
        }
        done.outcome.new += new;
        done.outcome.changed += changed.len();
        done.changed.extend(changed);
        Ok(current)
    }

    // ------------------------------------------------------ after all answers

    /// Gives the new articles their place, follows the rules for them and
    /// throws old ones away.
    fn settle(&self) -> Result<()> {
        let db = lock(&self.db);
        let done = lock(&self.done);
        let all = db.unchecked_transaction()?;
        let count = store::number(&db, "SELECT count(*) FROM entrytmp", [])?;
        // Their numbers say when they came, and go up with their dates.
        let base = (time::micros() as i64 - count).max(store::number(&db, "SELECT max(id) FROM entry", [])?);
        if count > 0 {
            db.execute(
                "INSERT OR IGNORE INTO entry(id,guid,title,author,content,link,date,lastSeen,hash,is_read,\
                 is_favorite,id_feed,tags,attributes) SELECT ?+n,guid,title,author,content,link,date,lastSeen,\
                 hash,is_read,is_favorite,id_feed,tags,attributes FROM (SELECT id AS i,row_number() OVER \
                 (ORDER BY date,id) AS n FROM entrytmp) JOIN entrytmp ON id=i ORDER BY n",
                [base],
            )?;
            db.execute("DELETE FROM entrytmp", [])?;
        }
        if count > 0 || !done.changed.is_empty() {
            self.rules(&db, base, &done)?;
        }
        let tree = store::tree(&db)?;
        for (category, feed) in tree.iter().flat_map(|c| c.feeds.iter().map(move |f| (c, f))) {
            if !done.feeds.contains(&feed.id) {
                continue;
            }
            let most = feed.attrs.get("keep_max_n_unread").int();
            let most = most.or(self.site.conf.get("mark_when").get("max_n_unread").int());
            if let Some(most) = most.filter(|n| *n >= 0) {
                let sql = "UPDATE entry SET is_read=1 WHERE id_feed=?1 AND is_read=0 AND id<=(SELECT id FROM \
                    entry WHERE id_feed=?1 AND is_read=0 ORDER BY id DESC LIMIT 1 OFFSET ?2)";
                db.execute(sql, [feed.id, most])?;
            }
            // Once a day is enough, and nothing goes on the first one.
            let mine = lock(&self.told).get(&feed.id.to_string()).get("purged").int();
            if mine.is_none_or(|last| last < time::now() - 86_400) {
                if mine.is_some() {
                    purge(&db, &self.site, category, feed)?;
                }
                self.tell(feed.id, "purged", &time::now().to_string());
            }
        }
        store::recount(&db)?;
        Ok(all.commit()?)
    }

    fn rules(&self, db: &Connection, base: i64, done: &Done) -> Result<()> {
        let conf = &self.site.conf;
        let new = format!("e.id>{base}");
        let all = format!("({new} OR e.id IN ({}))", store::list(&done.changed));
        let read = "UPDATE entry SET is_read=1 WHERE is_read=0 AND id IN";
        let star = "UPDATE entry SET is_favorite=1 WHERE is_favorite=0 AND id IN";
        // New articles named like one of the latest ones, or like each other.
        let twins = |column: &str, of: &str, most: i64| -> Result<()> {
            let from = format!("FROM entry e JOIN feed f ON f.id=e.id_feed WHERE {of}");
            db.execute_batch(&format!(
                "UPDATE entry SET is_read=1 WHERE is_read=0 AND id IN (SELECT e.id {from} AND {new} AND \
                 (e.{column} IN (SELECT {column} FROM (SELECT e.{column} {from} AND e.id<={base} ORDER BY e.id \
                 DESC LIMIT {most})) OR EXISTS (SELECT 1 FROM entry o JOIN feed p ON p.id=o.id_feed WHERE \
                 {} AND o.id>{base} AND o.id<e.id AND o.{column}=e.{column})))",
                of.replace("f.", "p.")
            ))?;
            Ok(())
        };
        for category in store::tree(db)? {
            let mut any = false;
            for feed in &category.feeds {
                let mine = format!("f.id={}", feed.id);
                let touched = done.news.contains(&feed.id)
                    || store::number(
                        db,
                        "SELECT count(*) FROM entry WHERE id>? AND id_feed=?",
                        [base, feed.id],
                    )? > 0;
                if !touched {
                    continue;
                }
                any = true;
                let own = |name: &str, usual: &str| {
                    feed.attrs.get(name).bool().unwrap_or(conf.get("mark_when").get(usual).yes())
                };
                if own("read_upon_reception", "reception") {
                    let mine = format!("SELECT e.id FROM entry e JOIN feed f ON f.id=e.id_feed WHERE {mine}");
                    db.execute(&format!("{read} ({mine} AND {all})"), [])?;
                }
                let most = match feed.attrs.get("read_when_same_title_in_feed") {
                    Val::Null => conf.get("mark_when").get("same_title_in_feed").int(),
                    own => own.int(),
                };
                if let Some(most) = most.filter(|n| *n > 0) {
                    twins("title", &mine, most)?;
                }
                self.act(db, &feed.attrs, "read", &format!("{mine} AND {all}"), read)?;
                self.act(db, &feed.attrs, "star", &format!("{mine} AND {new}"), star)?;
            }
            if !any {
                continue;
            }
            let mine = format!("f.category={}", category.id);
            for (name, column) in
                [("read_when_same_title_in_category", "title"), ("read_when_same_guid_in_category", "guid")]
            {
                if let Some(most) = category.attrs.get(name).int().filter(|n| *n > 0) {
                    twins(column, &mine, most)?;
                }
            }
            self.act(db, &category.attrs, "read", &format!("{mine} AND {all}"), read)?;
            self.act(db, &category.attrs, "star", &format!("{mine} AND {new}"), star)?;
        }
        self.act(db, &conf.all, "read", &all, read)?;
        self.act(db, &conf.all, "star", &new, star)?;
        for label in store::labels(db)? {
            let put = format!(
                "INSERT OR IGNORE INTO entrytag(id_tag,id_entry) SELECT {},id FROM entry WHERE id IN",
                label.id
            );
            self.act(db, &label.attrs, "label", &new, &put)?;
        }
        Ok(())
    }

    /// Does something with the articles that a rule's searches find.
    fn act(&self, db: &Connection, attrs: &Val, action: &str, which: &str, how: &str) -> Result<()> {
        for text in share::filters(attrs, action).lines().filter(|t| !t.trim().is_empty()) {
            let Ok(found) = view::search(&self.site, text, true) else {
                note(&self.site, "warning", "a filter cannot be understood");
                continue;
            };
            let mut sql =
                format!("{how} (SELECT e.id FROM entry e JOIN feed f ON f.id=e.id_feed WHERE {which} AND ");
            let mut values = vec![];
            found.sql(&mut sql, &mut values);
            sql.push(')');
            query::refill();
            db.execute(&sql, params_from_iter(values))?;
        }
        Ok(())
    }
}

/// Ends the address of a feed that is to be read whatever it says it is.
const FORCED: &str = "#force_feed";

/// Everything that decides what comes out of a feed.
fn settings(feed: &Feed) -> String {
    let mut attrs = feed.attrs.clone();
    for name in ["SimplePieHash", "feedIconUrl", "unicityCriteria", "hasBadGuids"] {
        attrs.put(name, Val::Null);
    }
    util::md5(format!("{} {} {} {}", feed.url, feed.kind, feed.path, attrs.json()).as_bytes())
}

/// A mark of what a feed says, without the parts that change every time. The
/// old app makes the same one.
fn settled(body: &[u8]) -> String {
    const DATES: [&str; 6] = ["lastBuildDate", "pubDate", "updated", "feedDate", "dc:date", "slash:comments"];
    let mut out = Vec::with_capacity(body.len());
    for part in body.chunks(1 << 20) {
        let part = without(part, |rest| {
            let name = DATES
                .iter()
                .find(|n| rest[1..].starts_with(n.as_bytes()) && rest.get(n.len() + 1) == Some(&b'>'))?;
            let text = &rest[name.len() + 2..];
            let end = text.iter().position(|b| *b == b'<').filter(|n| *n > 0)?;
            let tail = format!("</{name}>");
            text[end..].starts_with(tail.as_bytes()).then(|| name.len() + 2 + end + tail.len())
        });
        let part = without(&part, |rest| {
            let start = [&b"<media:starRating "[..], b"<media:statistics "]
                .into_iter()
                .find(|s| rest.starts_with(s))?;
            let text = &rest[start.len()..];
            let end = text.iter().position(|b| b"/<>".contains(b)).filter(|n| *n > 0)?;
            text[end..].starts_with(b"/>").then(|| start.len() + end + 2)
        });
        out.extend(without(&part, |rest| {
            let text = rest.strip_prefix(b"<!--")?;
            (0..=text.len().min(8192)).find_map(|at| match &text[at..] {
                t if t.starts_with(b"-->") => Some(4 + at + 3),
                t if t.starts_with(b"]]>") => Some(4 + at),
                _ => None,
            })
        }));
    }
    util::sha1(&out)
}

/// Leaves out what begins at a "<" for as many bytes as `how` says.
fn without(text: &[u8], how: impl Fn(&[u8]) -> Option<usize>) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.iter().position(|b| *b == b'<') {
        out.extend_from_slice(&rest[..at]);
        rest = &rest[at..];
        match how(rest) {
            Some(n) => rest = &rest[n..],
            None => {
                out.push(b'<');
                rest = &rest[1..];
            }
        }
    }
    out.extend_from_slice(rest);
    out
}

/// What each article is known by. When too many have nothing of their own,
/// another way is chosen and kept in the feed's settings.
fn known_by(attrs: &mut Val, items: &[Item]) -> Vec<String> {
    loop {
        let way =
            if attrs.get("hasBadGuids").yes() { "link".into() } else { attrs.get("unicityCriteria").text() };
        let all: Vec<String> = items.iter().map(|i| guid(i, &way)).collect();
        let mut seen = HashSet::new();
        let bad = all.iter().filter(|g| g.is_empty() || !seen.insert(g.as_str())).count();
        let fine = bad as f64 <= (items.len() as f64 * 0.05).round();
        let next = match &*way {
            _ if fine || attrs.get("unicityCriteriaForced").yes() => return all,
            "" | "link" => "sha1:link_published",
            "sha1:link_published" => "sha1:link_published_title",
            _ => return all,
        };
        attrs.put("hasBadGuids", Val::Null);
        attrs.put("unicityCriteria", next);
    }
}

fn guid(item: &Item, way: &str) -> String {
    let date = if item.date == 0 { String::new() } else { item.date.to_string() };
    let content = || item.content.replace('\u{a0}', "&nbsp;");
    let sha = |parts: &[&str]| {
        let text = parts.concat();
        if text.is_empty() { text } else { util::sha1(text.as_bytes()) }
    };
    let (link, title) = (&*item.link, &*item.named);
    let made = match way {
        "link" => link.to_string(),
        "sha1:link_published" => sha(&[link, &date]),
        "sha1:link_published_title" => sha(&[link, &date, title]),
        "sha1:link_published_title_content" => sha(&[link, &date, title, &content()]),
        "sha1:title" => sha(&[title]),
        "sha1:title_published" => sha(&[title, &date]),
        "sha1:title_published_content" => sha(&[title, &date, &content()]),
        "sha1:content" => sha(&[&content()]),
        "sha1:content_published" => sha(&[&content(), &date]),
        "sha1:published" => sha(&[&date]),
        _ => String::new(),
    };
    let first = [&made, &item.id].into_iter().find(|g| !g.is_empty());
    let text = match first {
        Some(g) => g.clone(),
        None if !link.is_empty() => sha(&[link, &date]),
        None if !title.is_empty() => sha(&[&date, title]),
        None => sha(&[&date, &content()]),
    };
    let text: String = text.chars().filter(|c| (' '..='\u{7f}').contains(c)).collect();
    head(text.trim(), 767).to_string()
}

/// Whether a stored article says the same as this one, whatever its form.
fn alike(old: &store::Entry, new: &Item) -> bool {
    let words = |html: &str| util::squeeze(&clean::words(html).replace('\u{a0}', " "));
    let text = |t: &str| util::squeeze(&parse::bare(&parse::bare(t)));
    let tags = |t: &str| t.split(['#', ',']).map(text).filter(|t| !t.is_empty()).collect::<Vec<_>>();
    let original = match old.attrs.get("original_content") {
        Val::Null => scrape::without_full(&old.content),
        own => own.text(),
    };
    text(&old.title) == text(&new.title)
        && plain(&old.link) == plain(&new.link)
        && text(&old.author) == text(&new.author)
        && tags(&old.tags) == tags(&new.tags)
        && (words(&original) == words(&new.content)
            || words(&words(&original)) == words(&words(&new.content)))
}

/// Throws old articles of a feed away, as its owner, its category or the
/// settings say.
pub fn purge(db: &Connection, site: &Site, category: &Category, feed: &Feed) -> Result<usize> {
    let own = [&feed.attrs, &category.attrs].into_iter().map(|a| a.get("archiving")).find(|a| !a.is_null());
    let rules = own.unwrap_or(site.conf.get("archiving"));
    let number = |name: &str| rules.get(name).int().filter(|n| *n > 0);
    let mut old = vec![];
    if let Some(since) = query::ago(rules.get("keep_period").str(), time::now(), &site.zone) {
        old.push(format!("lastSeen<{since}"));
    }
    let nth = |n: i64| {
        format!("(SELECT lastSeen FROM entry WHERE id_feed=?1 ORDER BY lastSeen DESC LIMIT 1 OFFSET {n})")
    };
    if let Some(most) = number("keep_max") {
        old.push(format!("lastSeen<={}", nth(most)));
    }
    if old.is_empty() {
        return Ok(0);
    }
    // What the feed still shows would come back.
    let mut sql = format!(
        "DELETE FROM entry WHERE id_feed=?1 AND lastSeen<(SELECT max(lastSeen) FROM entry WHERE id_feed=?1) AND ({})",
        old.join(" OR ")
    );
    for (name, test) in [
        ("keep_favourites", " AND is_favorite=0"),
        ("keep_unreads", " AND is_read=1"),
        ("keep_labels", " AND NOT EXISTS (SELECT 1 FROM entrytag WHERE id_entry=entry.id)"),
    ] {
        sql.push_str(if rules.get(name).yes() { test } else { "" });
    }
    if let Some(least) = number("keep_min") {
        sql += &format!(" AND lastSeen<{}", nth(least));
    }
    Ok(db.execute(&sql, [feed.id])?)
}

/// Writes a line into the user's log, which they can read on a page.
pub fn note(site: &Site, level: &str, text: &str) {
    let now = time::now();
    let date = time::mail(now, site.zone.at(now).0);
    let line = format!("[{date}] [{level}] --- {}\n", util::squeeze(text));
    let path = site.user.dir.join("log.txt");
    let _ = shorten(&path);
    let file = File::options().create(true).append(true).open(path);
    let _ = file.and_then(|mut f| f.write_all(line.as_bytes()));
}

/// Keeps the newer half of a log that has grown too long.
fn shorten(path: &Path) -> Result<()> {
    const MOST: u64 = 1 << 20;
    let mut file = File::open(path)?;
    if file.metadata()?.len() < MOST {
        return Ok(());
    }
    file.seek(SeekFrom::End(-(MOST as i64) / 2))?;
    let mut text = vec![];
    file.read_to_end(&mut text)?;
    let start = text.iter().position(|b| *b == b'\n').map_or(0, |n| n + 1);
    Ok(super::write(path, &text[start..])?)
}
