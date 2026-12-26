//! One account for books and feeds: name, password, sign-ins and devices, all in
//! `server.db`.

use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::books::people;
use crate::feeds::crypt;
use crate::http::{Req, Res};
use crate::session::Keeper;
use crate::{db, time, util};

/// The cookie of the web app, still with the first name of this server: with
/// another one everybody would have to sign in again.
const COOKIE: &str = "b-reader";
/// Days until an unused sign-in ends: one that should stay, one that should not.
const LONG: i64 = 365;
const SHORT: i64 = 2;
/// How many right passwords are remembered, because checking one takes long,
/// and for how many seconds.
const KNOWN: usize = 256;
const FRESH: i64 = 3600;

/// As much of a sign-in's key as tells one reader's devices apart.
const SHORT_KEY: usize = 16;

const TABLES: &str = "
CREATE TABLE IF NOT EXISTS account (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE,
    password TEXT NOT NULL,                 -- its hash
    admin INTEGER NOT NULL DEFAULT 0,
    books INTEGER NOT NULL UNIQUE,          -- user.id in books/app.db
    feeds TEXT NOT NULL UNIQUE,             -- folder in feeds/users
    look TEXT NOT NULL DEFAULT '{}');       -- settings of the web app
CREATE TABLE IF NOT EXISTS session (
    hash TEXT PRIMARY KEY,                  -- of the cookie or the token
    account INTEGER NOT NULL REFERENCES account ON DELETE CASCADE,
    device INTEGER NOT NULL,                -- 0 a browser, 1 an app
    label TEXT NOT NULL,
    made INTEGER NOT NULL,
    seen INTEGER NOT NULL,
    days INTEGER NOT NULL) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS session_account ON session (account);
CREATE TABLE IF NOT EXISTS taker (              -- apps that load what is sent to them
    hash TEXT PRIMARY KEY REFERENCES session ON DELETE CASCADE) WITHOUT ROWID;";

/// Somebody with an account.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Me {
    pub id: i64,
    pub name: String,
    pub admin: bool,
    /// The user in books/app.db.
    pub books: i64,
    /// The user's folder in feeds/users.
    pub feeds: String,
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

/// The token an app sends as "Bearer".
pub fn bearer<'a>(req: &'a Req) -> Option<&'a str> {
    let (how, token) = req.header("authorization")?.split_once(' ')?;
    how.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

impl Accounts {
    pub fn load(data: &Path) -> Result<Accounts> {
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
        if !accounts.all()?.iter().any(|a| a.admin) {
            let code = util::token(10).to_uppercase();
            eprintln!("<5>There is no administrator yet. Open /sign-in and use this code: {code}");
            *lock(&accounts.code) = Some(code);
        }
        Ok(accounts)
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

    /// The account of a user in books/app.db.
    pub fn of_books(&self, user: i64) -> Result<Option<Me>> {
        let sql = format!("SELECT {FIELDS} FROM account WHERE books = ?");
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
        if let Some(token) = bearer(req) {
            return self.session(token, true);
        }
        let Some((how, what)) = req.header("authorization").and_then(|h| h.split_once(' ')) else {
            return Ok(None);
        };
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
            && me.name.to_lowercase() == name.trim().to_lowercase()
        {
            return Ok(Some(me));
        }
        self.check(req, name, word)
    }

    /// The account of that name, whatever its capitals, and the hash of its
    /// password.
    fn called(&self, name: &str) -> Result<Option<(Me, String)>> {
        let name = name.trim().to_lowercase();
        let Some(me) = self.all()?.into_iter().find(|a| a.name.to_lowercase() == name) else {
            return Ok(None);
        };
        let sql = "SELECT password FROM account WHERE id = ?";
        let stored = lock(&self.db).query_row(sql, [me.id], |r| r.get(0))?;
        Ok(Some((me, stored)))
    }

    /// Whether the password belongs to the name. An app's token does not count:
    /// whoever has one could make themselves at home with it. Whoever guesses
    /// too often gets 429.
    pub fn check(&self, req: &Req, name: &str, word: &str) -> Result<Option<Me>> {
        // Before anything else: a known password is a guess like any other.
        let _turn = self.keeper.may_try(req.from())?;
        let Some((me, stored)) = self.called(name)? else {
            // As slow as for a name that exists.
            people::hashed(word)?;
            self.keeper.refused(req.from());
            return Ok(None);
        };
        // Apps ask for many things at once; the first of them was right.
        let (sum, now) = (hash(&format!("{}\0{word}\0{stored}", me.id)), time::now());
        {
            let mut known = lock(&self.known);
            known.retain(|k| k.1 > now);
            if known.iter().any(|k| k.0 == sum) {
                return Ok(Some(me));
            }
        }
        // Accounts that came from elsewhere have a bcrypt hash until they sign in.
        let right = people::fits(&stored, word) || stored.starts_with("$2") && crypt::fits(word, &stored);
        if !right {
            self.keeper.refused(req.from());
            return Ok(None);
        }
        self.keeper.welcome(req.from());
        if stored.starts_with("$2") {
            self.set_password(&me, word)?;
        }
        let mut known = lock(&self.known);
        if known.len() >= KNOWN {
            known.remove(0);
        }
        known.push((sum, now + FRESH));
        Ok(Some(me))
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

    /// Notes that the app that asks loads what is sent to it. Gives what the app
    /// is called there; None when it asks without a token of its own.
    pub fn takes(&self, req: &Req) -> Result<Option<String>> {
        let Some(key) = bearer(req).map(hash) else { return Ok(None) };
        let db = lock(&self.db);
        let new = "INSERT OR IGNORE INTO taker SELECT hash FROM session WHERE device AND hash = ?";
        db.prepare_cached(new)?.execute([&key])?;
        let there = db.prepare_cached("SELECT 1 FROM taker WHERE hash = ?")?.exists([&key])?;
        Ok(there.then(|| key[..SHORT_KEY].into()))
    }

    /// The apps that do, by what they are called there, with their labels.
    pub fn takers(&self, me: &Me) -> Result<Vec<(String, String)>> {
        let db = lock(&self.db);
        let sql = "SELECT substr(hash, 1, ?), label FROM taker JOIN session USING (hash)
                   WHERE account = ? ORDER BY seen DESC, made DESC";
        let mut stmt = db.prepare_cached(sql)?;
        let all = stmt.query_map(params![SHORT_KEY as i64, me.id], |r| Ok((r.get(0)?, r.get(1)?)))?;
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

    pub fn add(&self, name: &str, word: &str, admin: bool, books: i64, feeds: &str) -> Result<Me> {
        let hashed = people::hashed(word)?;
        let db = lock(&self.db);
        let sql = "INSERT INTO account (name, password, admin, books, feeds) VALUES (?, ?, ?, ?, ?)";
        db.execute(sql, params![name, hashed, admin, books, feeds])?;
        let id = db.last_insert_rowid();
        drop(db);
        self.get(id)?.context("the account is gone")
    }

    pub fn is_free(&self, name: &str, but: i64) -> Result<bool> {
        let name = name.trim().to_lowercase();
        Ok(!self.all()?.iter().any(|a| a.id != but && a.name.to_lowercase() == name))
    }

    /// Writes back what may change: name and rights.
    pub fn save(&self, me: &Me) -> Result<()> {
        let sql = "UPDATE account SET name = ?, admin = ? WHERE id = ?";
        lock(&self.db).execute(sql, params![me.name, me.admin, me.id])?;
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

    pub fn set_password(&self, me: &Me, word: &str) -> Result<()> {
        lock(&self.known).clear();
        let sql = "UPDATE account SET password = ? WHERE id = ?";
        lock(&self.db).execute(sql, params![people::hashed(word)?, me.id])?;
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
