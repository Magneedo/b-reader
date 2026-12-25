//! One account for books and feeds. Names, sign-ins and devices are kept in
//! `server.db`; the passwords stay where Calibre-Web and FreshRSS look for them,
//! so there is one truth and the old programs could go on at any time.

use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::books::Books;
use crate::books::people;
use crate::feeds::{Rss, crypt};
use crate::http::{Req, Res, Status};
use crate::session::Keeper;
use crate::{db, time, util};

/// The cookie of the web app.
const COOKIE: &str = "b-reader";
/// Days until an unused sign-in ends: one that should stay, one that should not.
const LONG: i64 = 365;
const SHORT: i64 = 2;
/// How many right passwords are remembered, because checking one takes long,
/// and for how many seconds.
const KNOWN: usize = 256;
const FRESH: i64 = 3600;

const TABLES: &str = "
CREATE TABLE IF NOT EXISTS account (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE,
    admin INTEGER NOT NULL DEFAULT 0,
    books INTEGER UNIQUE,                   -- user.id in books/app.db
    feeds TEXT UNIQUE,                      -- folder in feeds/users
    look TEXT NOT NULL DEFAULT '{}');       -- settings of the web app
CREATE TABLE IF NOT EXISTS session (
    hash TEXT PRIMARY KEY,                  -- of the cookie or the token
    account INTEGER NOT NULL REFERENCES account ON DELETE CASCADE,
    device INTEGER NOT NULL,                -- 0 a browser, 1 an app
    label TEXT NOT NULL,
    made INTEGER NOT NULL,
    seen INTEGER NOT NULL,
    days INTEGER NOT NULL) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS session_account ON session (account);";

/// Somebody with an account.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Me {
    pub id: i64,
    pub name: String,
    pub admin: bool,
    /// The user in books/app.db.
    pub books: Option<i64>,
    /// The user's folder in feeds/users.
    pub feeds: Option<String>,
    /// What the web app remembers, as JSON.
    pub look: String,
}

const FIELDS: &str = "account.id, name, admin, books, feeds, look";

impl Me {
    fn row(r: &Row) -> rusqlite::Result<Me> {
        Ok(Me {
            id: r.get(0)?,
            name: r.get(1)?,
            admin: r.get(2)?,
            books: r.get(3)?,
            feeds: r.get(4)?,
            look: r.get(5)?,
        })
    }

    /// What the web app remembers under this name.
    pub fn look(&self, key: &str) -> serde_json::Value {
        let mut all: serde_json::Value = serde_json::from_str(&self.look).unwrap_or_default();
        all[key].take()
    }
}

/// A sign-in as the settings show it.
pub struct Session {
    pub key: String,
    pub label: String,
    pub device: bool,
    pub made: i64,
    pub seen: i64,
    /// The one that asks.
    pub this: bool,
}

pub struct Accounts {
    db: Mutex<Connection>,
    keeper: Keeper,
    /// Right passwords, and until when they need no check.
    known: Mutex<Vec<(String, i64)>>,
    /// What the first administrator must know, while there is none.
    code: Mutex<Option<String>>,
}

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

fn hash(token: &str) -> String {
    util::sha256(token.as_bytes())
}

impl Accounts {
    pub fn load(data: &Path, books: &Books, feeds: &Rss) -> Result<Accounts> {
        let path = data.join("server.db");
        // Private from the start: whoever reads it knows who signs in.
        let mut how = std::fs::File::options();
        std::os::unix::fs::OpenOptionsExt::mode(&mut how, 0o600);
        how.append(true)
            .create(true)
            .open(&path)
            .with_context(|| format!("cannot write {}", path.display()))?;
        let db = db::open(&path)?;
        db.execute_batch(TABLES)?;
        let accounts = Accounts {
            db: Mutex::new(db),
            keeper: Keeper::default(),
            known: Mutex::default(),
            code: Mutex::default(),
        };
        accounts.adopt(books, feeds)?;
        if !accounts.all()?.iter().any(|a| a.admin) {
            let code = util::token(10).to_uppercase();
            eprintln!("<5>There is no administrator yet. Open /sign-in and use this code: {code}");
            *lock(&accounts.code) = Some(code);
        }
        Ok(accounts)
    }

    /// Makes accounts for users that only one of the old programs knows, and
    /// forgets those that are gone. Somebody alone on both sides is one person.
    fn adopt(&self, books: &Books, feeds: &Rss) -> Result<()> {
        let users = people::users(&*books.db()?)?;
        let users: Vec<_> = users.into_iter().filter(|u| !u.guest()).collect();
        let readers = feeds.names()?;
        let mut db = lock(&self.db);
        let db = db.transaction()?;
        let first = !db.prepare("SELECT 1 FROM account")?.exists([])?;
        let mut stmt = db.prepare(&format!("SELECT {FIELDS} FROM account"))?;
        let known: Vec<Me> = stmt.query_map([], Me::row)?.collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        for a in &known {
            let user = a.books.and_then(|id| users.iter().find(|u| u.id == id));
            let reader = a.feeds.as_ref().filter(|f| readers.contains(f));
            let admin = user.map_or(a.admin, |u| u.may(people::ADMIN));
            if user.is_none() && reader.is_none() {
                db.execute("DELETE FROM account WHERE id = ?", [a.id])?;
            } else if (user.map(|u| u.id), reader, admin) != (a.books, a.feeds.as_ref(), a.admin) {
                let sql = "UPDATE account SET books = ?, feeds = ?, admin = ? WHERE id = ?";
                db.execute(sql, params![user.map(|u| u.id), reader, admin, a.id])?;
            }
        }
        let admins: Vec<_> = users.iter().filter(|u| u.may(people::ADMIN)).collect();
        let same = first && admins.len() == 1 && readers.len() == 1;
        for u in users.iter().filter(|u| !known.iter().any(|a| a.books == Some(u.id))) {
            let admin = u.may(people::ADMIN);
            let reader = readers.first().filter(|_| same && admin);
            insert(&db, &u.name, admin, Some(u.id), reader.map(String::as_str))?;
        }
        for (i, name) in readers.iter().enumerate() {
            if !same && !known.iter().any(|a| a.feeds.as_ref() == Some(name)) {
                insert(&db, name, i == 0 && admins.is_empty(), None, Some(name))?;
            }
        }
        db.commit()?;
        Ok(())
    }

    pub fn all(&self) -> Result<Vec<Me>> {
        let db = lock(&self.db);
        let mut stmt = db.prepare_cached(&format!("SELECT {FIELDS} FROM account ORDER BY name"))?;
        Ok(stmt.query_map([], Me::row)?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn get(&self, id: i64) -> Result<Option<Me>> {
        let sql = format!("SELECT {FIELDS} FROM account WHERE id = ?");
        Ok(lock(&self.db).prepare_cached(&sql)?.query_row([id], Me::row).optional()?)
    }

    /// The account a Calibre-Web user belongs to.
    pub fn of_books(&self, user: i64) -> Result<Option<Me>> {
        let sql = format!("SELECT {FIELDS} FROM account WHERE books = ?");
        Ok(lock(&self.db).prepare_cached(&sql)?.query_row([user], Me::row).optional()?)
    }

    /// The account a FreshRSS user belongs to.
    pub fn of_feeds(&self, user: &str) -> Result<Option<Me>> {
        let sql = format!("SELECT {FIELDS} FROM account WHERE feeds = ?");
        Ok(lock(&self.db).prepare_cached(&sql)?.query_row([user], Me::row).optional()?)
    }

    // ------------------------------------------------------------ who asks

    fn session(&self, token: &str, device: bool) -> Result<Option<Me>> {
        let (key, now) = (hash(token), time::now());
        let db = lock(&self.db);
        let sql = format!(
            "SELECT {FIELDS}, seen FROM session JOIN account ON account.id = account
             WHERE hash = ? AND device = ? AND (device OR seen + days * 86400 > ?)"
        );
        let found = db
            .prepare_cached(&sql)?
            .query_row(params![key, device, now], |r| Ok((Me::row(r)?, r.get::<_, i64>(6)?)));
        let Some((me, seen)) = found.optional()? else { return Ok(None) };
        if seen + 3600 < now {
            db.execute("UPDATE session SET seen = ? WHERE hash = ?", params![now, key])?;
        }
        Ok(Some(me))
    }

    /// Whose app this token belongs to.
    pub fn token(&self, token: &str) -> Result<Option<Me>> {
        self.session(token, true)
    }

    /// Who uses the web app, from its cookie.
    pub fn visitor(&self, req: &Req) -> Result<Option<Me>> {
        req.cookie(COOKIE).map_or(Ok(None), |token| self.session(token, false))
    }

    /// Which app asks: a token as "Bearer", or a name with a password or token
    /// as "Basic".
    pub fn device(&self, req: &Req) -> Result<Option<Me>> {
        let Some((how, what)) = req.header("authorization").and_then(|h| h.split_once(' ')) else {
            return Ok(None);
        };
        if how.eq_ignore_ascii_case("bearer") {
            return self.session(what.trim(), true);
        }
        let pair = util::unb64(what).filter(|_| how.eq_ignore_ascii_case("basic"));
        let pair = pair.map(|p| String::from_utf8_lossy(&p).into_owned());
        match pair.as_deref().and_then(|p| p.split_once(':')) {
            Some((name, word)) => self.app(req, name, word),
            None => Ok(None),
        }
    }

    /// Whether an app may ask in this name, with its own token or the password.
    pub fn app(&self, req: &Req, name: &str, word: &str) -> Result<Option<Me>> {
        if let Some(me) = self.session(word, true)?
            && self.called(name)?.iter().any(|w| w.0.id == me.id)
        {
            return Ok(Some(me));
        }
        self.check(req, name, word)
    }

    /// Who the name can mean, with the passwords that count for each: that of
    /// the account, or the one either old program knows.
    fn called(&self, name: &str) -> Result<Vec<(Me, String)>> {
        let app = crate::server();
        let name = name.trim();
        let books = |id: i64| -> Result<Option<people::User>> { people::user(&*app.books.db()?, id) };
        let user = people::named(&*app.books.db()?, name)?.filter(|u| !u.guest());
        let reader = app.feeds.user(name)?.map(|u| u.name.clone());
        let mut who: Vec<(Me, String)> = vec![];
        for me in self.all()? {
            let own = me.name.to_lowercase() == name.to_lowercase();
            if me.books.is_some() && (own || user.as_ref().map(|u| u.id) == me.books) {
                let stored = books(me.books.unwrap_or(0))?.map(|u| u.password).unwrap_or_default();
                who.push((me.clone(), stored));
            }
            if let Some(feeds) = &me.feeds
                && (own || reader == me.feeds)
                && let Some(user) = app.feeds.user(feeds)?
                && user.conf()?.get("enabled").yes()
            {
                who.push((me.clone(), user.conf()?.get("passwordHash").text()));
            }
        }
        Ok(who)
    }

    /// Whether the password belongs to the name. An app's token does not count:
    /// whoever has one could make themselves at home with it. Whoever guesses
    /// too often gets 429.
    pub fn check(&self, req: &Req, name: &str, word: &str) -> Result<Option<Me>> {
        let (name, who) = (name.trim(), self.called(name)?);
        let sum = |stored: &str| hash(&format!("{name}\0{word}\0{stored}"));
        // Before anything else: a known password is a guess like any other.
        let _turn = self.keeper.may_try(req.from())?;
        // Apps ask for many things at once; the first of them was right.
        let now = time::now();
        lock(&self.known).retain(|k| k.1 > now);
        let known = |stored: &str| lock(&self.known).iter().any(|k| k.0 == sum(stored));
        if let Some((me, _)) = who.iter().find(|w| known(&w.1)) {
            return Ok(Some(me.clone()));
        }
        for (me, stored) in &who {
            if people::fits(stored, word) || stored.starts_with("$2") && crypt::fits(word, stored) {
                self.keeper.welcome(req.from());
                let mut known = lock(&self.known);
                if known.len() >= KNOWN {
                    known.remove(0);
                }
                known.push((sum(stored), now + FRESH));
                return Ok(Some(me.clone()));
            }
        }
        if who.is_empty() {
            // As slow as for a name that exists.
            people::hashed(word)?;
        }
        self.keeper.refused(req.from());
        Ok(None)
    }

    // -------------------------------------------------------------- signing in

    fn open(&self, me: &Me, device: bool, label: &str, days: i64) -> Result<String> {
        let (token, now) = (util::token(32), time::now());
        let db = lock(&self.db);
        db.execute("DELETE FROM session WHERE NOT device AND seen + days * 86400 < ?", [now])?;
        db.execute(
            "INSERT INTO session (hash, account, device, label, made, seen, days) VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![hash(&token), me.id, device, util::cut(label.trim(), 80), now, now, days],
        )?;
        Ok(token)
    }

    /// A token for an app, which can use it instead of the password.
    pub fn new_device(&self, me: &Me, label: &str) -> Result<String> {
        self.open(me, true, label, LONG)
    }

    /// Signs a browser in; `long` keeps it so when it closes.
    pub fn enter(&self, req: &Req, res: Res, me: &Me, long: bool) -> Result<Res> {
        let days = if long { LONG } else { SHORT };
        let token = self.open(me, false, &browser(req.header("user-agent").unwrap_or("")), days)?;
        Ok(res.cookie(COOKIE, &token, long.then_some(days)))
    }

    pub fn leave(&self, req: &Req, res: Res) -> Result<Res> {
        lock(&self.known).clear();
        if let Some(token) = req.cookie(COOKIE) {
            lock(&self.db).execute("DELETE FROM session WHERE hash = ?", [hash(token)])?;
        }
        Ok(res.cookie(COOKIE, "", Some(0)))
    }

    /// Browsers and apps that are signed in, the last used first.
    pub fn sessions(&self, req: &Req, me: &Me) -> Result<Vec<Session>> {
        let this = req.cookie(COOKIE).map(hash).unwrap_or_default();
        let db = lock(&self.db);
        let sql = "SELECT hash, label, device, made, seen FROM session
                   WHERE account = ? AND (device OR seen + days * 86400 > ?) ORDER BY seen DESC, made DESC";
        let mut stmt = db.prepare_cached(sql)?;
        let all = stmt.query_map(params![me.id, time::now()], |r| {
            let key: String = r.get(0)?;
            let this = key == this;
            Ok(Session { key, label: r.get(1)?, device: r.get(2)?, made: r.get(3)?, seen: r.get(4)?, this })
        })?;
        Ok(all.collect::<rusqlite::Result<_>>()?)
    }

    /// Ends an app's own sign-in.
    pub fn end_device(&self, token: &str) -> Result<()> {
        lock(&self.db).execute("DELETE FROM session WHERE device AND hash = ?", [hash(token)])?;
        Ok(())
    }

    /// Ends one sign-in of this account.
    pub fn end(&self, me: &Me, key: &str) -> Result<()> {
        lock(&self.db).execute("DELETE FROM session WHERE account = ? AND hash = ?", params![me.id, key])?;
        Ok(())
    }

    /// Ends all sign-ins but the one that asks; browsers only, or apps too.
    pub fn end_others(&self, req: Option<&Req>, me: &Me, apps: bool) -> Result<()> {
        lock(&self.known).clear();
        let this = req.and_then(|r| r.cookie(COOKIE)).map(hash).unwrap_or_default();
        let sql = "DELETE FROM session WHERE account = ? AND hash <> ? AND device <= ?";
        lock(&self.db).execute(sql, params![me.id, this, apps])?;
        Ok(())
    }

    // ------------------------------------------------------------- changing

    /// A new account around a user of either old program.
    pub fn add(&self, name: &str, admin: bool, books: Option<i64>, feeds: Option<&str>) -> Result<Me> {
        let id = insert(&lock(&self.db), name, admin, books, feeds)?;
        self.get(id)?.context("the account is gone")
    }

    pub fn is_free(&self, name: &str, but: i64) -> Result<bool> {
        let name = name.trim().to_lowercase();
        Ok(!self.all()?.iter().any(|a| a.id != but && a.name.to_lowercase() == name))
    }

    /// Writes back what may change: name, rights, both sides and the look.
    pub fn save(&self, me: &Me) -> Result<()> {
        let sql = "UPDATE account SET name = ?, admin = ?, books = ?, feeds = ?, look = ? WHERE id = ?";
        lock(&self.db).execute(sql, params![me.name, me.admin, me.books, me.feeds, me.look, me.id])?;
        Ok(())
    }

    /// Keeps something the web app should remember, like a sort order.
    pub fn remember(&self, me: &Me, key: &str, value: impl Into<serde_json::Value>) -> Result<()> {
        let sql = "UPDATE account SET look = json_set(look, '$.' || ?, json(?)) WHERE id = ?";
        lock(&self.db).execute(sql, params![key, value.into().to_string(), me.id])?;
        Ok(())
    }

    pub fn remove(&self, id: i64) -> Result<()> {
        lock(&self.db).execute("DELETE FROM account WHERE id = ?", [id])?;
        Ok(())
    }

    /// Makes two accounts one: `to` gets the side it lacks from `from`.
    pub fn join(&self, to: &Me, from: &Me) -> Result<()> {
        if to.id == from.id
            || to.books.is_some() == from.books.is_some()
            || to.feeds.is_some() == from.feeds.is_some()
        {
            bail!(Status(400));
        }
        crate::server().sync.join(to, from)?;
        let mut db = lock(&self.db);
        let db = db.transaction()?;
        db.execute("DELETE FROM account WHERE id = ?", [from.id])?;
        let sql = "UPDATE account SET books = ifnull(books, ?), feeds = ifnull(feeds, ?) WHERE id = ?";
        db.execute(sql, params![from.books, from.feeds, to.id])?;
        Ok(db.commit()?)
    }

    /// Writes a new password where both old programs look.
    pub fn set_password(&self, me: &Me, word: &str) -> Result<()> {
        lock(&self.known).clear();
        let app = crate::server();
        if let Some(id) = me.books {
            let hashed = people::hashed(word)?;
            let db = app.books.db()?;
            db.execute("UPDATE user SET password = ? WHERE id = ?", params![hashed, id])?;
            db.commit()?;
        }
        if let Some(name) = &me.feeds {
            let user = app.feeds.user(name)?.ok_or(Status(404))?;
            let hashed = crypt::hash(word).context("the password cannot be stored")?;
            user.change(|all| all.put("passwordHash", hashed))?;
        }
        Ok(())
    }

    // ------------------------------------------------------- the very first

    /// Whether nobody runs this place yet.
    pub fn is_new(&self) -> bool {
        lock(&self.code).is_some()
    }

    /// Whether this is the code from the log.
    pub fn knows(&self, req: &Req, code: &str) -> Result<bool> {
        let _turn = self.keeper.may_try(req.from())?;
        let right = lock(&self.code).as_ref().is_some_and(|c| util::same(c, &code.trim().to_uppercase()));
        if !right {
            self.keeper.refused(req.from());
        }
        Ok(right)
    }

    /// There is an administrator now.
    pub fn settled(&self) {
        *lock(&self.code) = None;
    }
}

/// The name may be taken by somebody the other old program knows.
fn insert(db: &Connection, name: &str, admin: bool, books: Option<i64>, feeds: Option<&str>) -> Result<i64> {
    let sql =
        "INSERT INTO account (name, admin, books, feeds) VALUES (?, ?, ?, ?) ON CONFLICT (name) DO NOTHING";
    for more in ["", " (feeds)", " (feeds 2)", " (feeds 3)"] {
        if db.execute(sql, params![format!("{name}{more}"), admin, books, feeds])? > 0 {
            return Ok(db.last_insert_rowid());
        }
    }
    bail!("there is no name left for {name}")
}

/// "Firefox on Linux", as far as a browser says so.
fn browser(agent: &str) -> String {
    let find = |all: &[(&str, &'static str)]| all.iter().find(|a| agent.contains(a.0)).map(|a| a.1);
    let what = find(&[
        ("Firefox/", "Firefox"),
        ("FxiOS/", "Firefox"),
        ("Edg", "Edge"),
        ("OPR/", "Opera"),
        ("CriOS/", "Chrome"),
        ("Chrome/", "Chrome"),
        ("Safari/", "Safari"),
    ]);
    let on = find(&[
        ("iPhone", "iPhone"),
        ("iPad", "iPad"),
        ("Android", "Android"),
        ("Windows", "Windows"),
        ("Mac OS X", "Mac"),
        ("Linux", "Linux"),
    ]);
    match (what, on) {
        (Some(what), Some(on)) => format!("{what} on {on}"),
        (what, on) => what.or(on).unwrap_or("Browser").into(),
    }
}
