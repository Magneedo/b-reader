//! The library: pages to browse, read and edit it, catalogues for reading apps
//! (OPDS) and the sync of Kobo readers.
//!
//! The library is Calibre's, and `app.db` beside it is what Calibre-Web kept:
//! accounts, shelves and reading states. Both stay as they were, so the old
//! program could go on at any time.

pub mod admin;
mod audio;
mod blank;
mod comic;
mod edit;
mod editor;
mod extract;
mod files;
mod find;
mod intake;
mod kepub;
mod kobo;
mod languages;
mod library;
mod many;
mod opds;
mod opf;
pub mod pages;
mod pdf;
pub mod people;
mod pictures;
mod reader;
mod search;
mod shelves;
mod tags;
pub mod users;

use std::collections::HashMap;
use std::ops::Deref;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use anyhow::{Context, Result, bail};
use rusqlite::functions::FunctionFlags;
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, params};

use crate::accounts;
use crate::http::{Req, Res, Status, asset};
use crate::sync::Change;
use crate::{db, util};
use people::User;

pub struct Books {
    /// Calibre's library.
    library: PathBuf,
    /// Ours: small covers, temporary files.
    cache: PathBuf,
    config: PathBuf,
    /// Where places and favourites are.
    own: PathBuf,
    open: Mutex<Open>,
    set: RwLock<Arc<Settings>>,
    jobs: Mutex<Vec<files::Job>>,
}

struct Open {
    db: Connection,
    /// Which file the library was, to notice when another takes its place.
    file: (u64, u64),
}

/// The settings of the old program that still mean something.
#[derive(Clone, Default)]
pub struct Settings {
    pub name: String,
    pub per_page: i64,
    pub random: i64,
    pub authors_max: usize,
    pub read_column: i64,
    pub articles: Vec<String>,
    pub ignore: String,
    pub uploading: bool,
    pub anonymous: bool,
    pub registration: bool,
    pub kobo: bool,
    pub store: bool,
    pub embed: bool,
    /// Folders and files with plain letters only.
    pub plain_files: bool,
    /// Extensions people may upload.
    pub formats: Vec<String>,
    pub role: i64,
    pub sees: i64,
    pub language: String,
    pub denied_tags: String,
    pub allowed_tags: String,
    pub denied_values: String,
    pub allowed_values: String,
    pub restricted_column: i64,
    /// Where the values of the restricted column are.
    pub limited: Option<String>,
    pub google_key: String,
    pub policy: bool,
    pub password_length: i64,
    pub password_digit: bool,
    pub password_lower: bool,
    pub password_upper: bool,
    pub password_letter: bool,
    pub password_special: bool,
}

/// Who asks, and the rules that apply.
pub struct Me {
    pub user: User,
    /// The account of the web app; none for guests.
    pub account: Option<accounts::Me>,
    pub set: Arc<Settings>,
    /// Values for the names in `scope`.
    pub values: Vec<(&'static str, Value)>,
    /// The Kobo's key, when it asks.
    pub token: String,
}

/// The databases for as long as a request needs them. What it wrote is undone
/// unless it ends with `commit`.
pub struct Db<'a>(MutexGuard<'a, Open>);

impl Deref for Db<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.0.db
    }
}

impl Db<'_> {
    pub fn commit(&self) -> Result<()> {
        Ok(self.execute_batch("COMMIT; BEGIN")?)
    }
}

impl Drop for Db<'_> {
    fn drop(&mut self) {
        let _ = self.0.db.execute_batch("ROLLBACK");
    }
}

fn open(config: &Path, library: &Path, own: &Path) -> Result<Open> {
    let db = db::open(&config.join("app.db"))?;
    let path = library.join("metadata.db");
    let info = std::fs::metadata(&path).with_context(|| format!("cannot open {}", path.display()))?;
    db.execute("ATTACH DATABASE ? AS lib", [path.to_str().context("odd path")?])?;
    db.execute("ATTACH DATABASE ? AS own", [own.to_str().context("odd path")?])?;
    // The library may be copied over while we run, so it is neither mapped nor
    // given a write-ahead log.
    db.execute_batch("PRAGMA lib.mmap_size = 0; PRAGMA lib.synchronous = NORMAL;")?;
    let (pure, any) = (FunctionFlags::SQLITE_DETERMINISTIC, FunctionFlags::empty());
    db.create_scalar_function("plain", 1, pure, |c| Ok(c.get_raw(0).as_str_or_null()?.map(library::plain)))?;
    // Calibre's triggers call these two.
    db.create_scalar_function("uuid4", 0, any, |_| Ok(uuid4()))?;
    db.create_scalar_function("title_sort", 1, pure, |c| c.get::<Option<String>>(0))?;
    Ok(Open { db, file: (info.dev(), info.ino()) })
}

pub fn uuid4() -> String {
    let mut b = util::random::<16>();
    b[6] = b[6] & 15 | 64;
    b[8] = b[8] & 63 | 128;
    uuid(&b)
}

pub fn uuid(b: &[u8]) -> String {
    let h = util::hex(b);
    [&h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32]].join("-")
}

impl Settings {
    fn load(db: &Connection) -> Result<Settings> {
        let mut stmt = db.prepare("SELECT * FROM settings LIMIT 1")?;
        let names: Vec<String> = stmt.column_names().map(|n| n.to_string()).collect();
        let all: HashMap<String, Value> = stmt
            .query_row([], |r| names.iter().enumerate().map(|(i, n)| Ok((n.clone(), r.get(i)?))).collect())?;
        let text = |name: &str| match all.get(name) {
            Some(Value::Text(t)) => t.clone(),
            _ => String::new(),
        };
        let number = |name: &str, or: i64| match all.get(name) {
            Some(Value::Integer(n)) => *n,
            Some(Value::Text(t)) => t.parse().unwrap_or(or),
            _ => or,
        };
        let on = |name: &str| number(name, 0) != 0;
        let mut set = Settings {
            name: text("config_calibre_web_title"),
            per_page: number("config_books_per_page", 60).clamp(1, 500),
            random: number("config_random_books", 4).clamp(0, 60),
            authors_max: number("config_authors_max", 0).max(0) as usize,
            read_column: number("config_read_column", 0),
            articles: articles(&text("config_title_regex")),
            ignore: text("config_columns_to_ignore"),
            uploading: on("config_uploading"),
            anonymous: on("config_anonbrowse"),
            registration: on("config_public_reg"),
            kobo: on("config_kobo_sync"),
            store: on("config_kobo_proxy"),
            embed: on("config_embed_metadata"),
            plain_files: on("config_unicode_filename"),
            formats: text("config_upload_formats").split(',').map(|f| f.trim().to_lowercase()).collect(),
            role: number("config_default_role", 0),
            sees: number("config_default_show", 0),
            language: text("config_default_language"),
            denied_tags: text("config_denied_tags"),
            allowed_tags: text("config_allowed_tags"),
            denied_values: text("config_denied_column_value"),
            allowed_values: text("config_allowed_column_value"),
            restricted_column: number("config_restricted_column", 0),
            limited: None,
            google_key: text("config_googlebooks_api_key"),
            policy: on("config_password_policy"),
            password_length: number("config_password_min_length", 8),
            password_digit: on("config_password_number"),
            password_lower: on("config_password_lower"),
            password_upper: on("config_password_upper"),
            password_letter: on("config_password_character"),
            password_special: on("config_password_special"),
        };
        // Columns that are gone from the library count for nothing.
        let nobody = Me::nobody(Arc::default());
        let columns = library::columns(db, &nobody)?;
        if !columns.iter().any(|c| c.id == set.read_column && c.kind == "bool" && !c.linked) {
            set.read_column = 0;
        }
        let limited = columns.iter().find(|c| c.id == set.restricted_column);
        set.limited = limited.map(|c| c.source());
        Ok(set)
    }

    /// Whether the owner hides this column. The setting is a pattern like
    /// "Internal|Old.*".
    pub fn ignored(&self, name: &str) -> bool {
        let words = self.ignore.trim_matches(['^', '$', '(', ')']).split('|').filter(|w| !w.is_empty());
        words.into_iter().any(|w| name.starts_with(w.trim_end_matches(['.', '*'])))
    }

    /// The name on the pages. The old program's own name says nothing here.
    pub fn title(&self) -> &str {
        if matches!(self.name.as_str(), "" | "Calibre-Web") { "Books" } else { &self.name }
    }
}

impl Settings {
    /// "A,The,L'" as the rule the old program reads.
    pub fn rule(words: &str) -> String {
        let quoted = |w: &str| -> String {
            w.chars().flat_map(|c| [(!c.is_alphanumeric()).then_some('\\'), Some(c)]).flatten().collect()
        };
        let all: Vec<String> = words.split(',').filter(|w| !w.is_empty()).map(quoted).collect();
        // Without words nothing may match.
        if all.is_empty() { "^(\\b\\B)\\s+".into() } else { format!("^({})\\s+", all.join("|")) }
    }
}

/// The words in a rule like `^(A|The|L\')\s+`.
fn articles(rule: &str) -> Vec<String> {
    let inner = util::between(rule, "(", ")").unwrap_or("");
    let words = inner.split('|').filter(|w| !w.contains("\\b"));
    words.map(|w| w.replace('\\', "")).filter(|w| !w.is_empty()).collect()
}

impl Books {
    pub fn load(library: &Path, config: &Path, cache: &Path, own: &Path) -> Result<Books> {
        std::fs::create_dir_all(cache).with_context(|| format!("cannot write to {}", cache.display()))?;
        let (library, config, cache) = (library.to_path_buf(), config.to_path_buf(), cache.to_path_buf());
        blank::make(&library, &config)?;
        let open = open(&config, &library, own)?;
        let set = Arc::new(Settings::load(&open.db)?);
        let books = Books {
            library,
            cache,
            config,
            own: own.to_path_buf(),
            open: Mutex::new(open),
            set: RwLock::new(set),
            jobs: Mutex::default(),
        };
        books.rules()?;
        Ok(books)
    }

    pub fn settings(&self) -> Arc<Settings> {
        self.set.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Reads the settings again after a change.
    pub fn rules(&self) -> Result<()> {
        let set = {
            let db = self.db()?;
            let set = Arc::new(Settings::load(&db)?);
            let words = set.articles.clone();
            db.create_scalar_function("title_sort", 1, FunctionFlags::SQLITE_DETERMINISTIC, move |c| {
                Ok(c.get_raw(0).as_str_or_null()?.map(|t| library::title_sort(t, &words)))
            })?;
            set
        };
        *self.set.write().unwrap_or_else(|e| e.into_inner()) = set;
        Ok(())
    }

    pub fn db(&self) -> Result<Db<'_>> {
        let mut held = self.open.lock().unwrap_or_else(|e| e.into_inner());
        let file = std::fs::metadata(self.library.join("metadata.db")).map(|i| (i.dev(), i.ino()));
        let replaced = file.is_ok_and(|f| f != held.file);
        if replaced {
            *held = open(&self.config, &self.library, &self.own)?;
        }
        held.db.execute_batch("BEGIN")?;
        let db = Db(held);
        if replaced {
            drop(db);
            self.rules()?;
            return self.db();
        }
        Ok(db)
    }

    /// The library's side of an account, or the guest if there may be one.
    pub fn who(&self, me: Option<&accounts::Me>) -> Result<Option<Me>> {
        let set = self.settings();
        let db = self.db()?;
        if let Some(me) = me
            && let Some(user) = me.books.map_or(Ok(None), |id| people::user(&db, id))?
        {
            return Ok(Some(Me::new(user, set).with(me)));
        }
        let guest = people::guest(&db, &set)?.map(|u| Me::new(u, set));
        Ok(guest.map(|g| if let Some(me) = me { g.with(me) } else { g }))
    }

    /// Who sent the request, from the Kobo's key in its address.
    fn device(&self, token: &str) -> Result<Me> {
        let db = self.db()?;
        let sql = "SELECT user_id FROM remote_auth_token WHERE auth_token = ? AND token_type = 1";
        let id = db.prepare_cached(sql)?.query_row([token], |r| r.get::<_, i64>(0));
        let user = id.ok().map(|id| people::user(&db, id)).transpose()?.flatten();
        drop(db);
        let mut me = Me::new(user.ok_or(Status(401))?, self.settings());
        me.token = token.to_string();
        if let Some(account) = crate::server().accounts.of_books(me.user.id)? {
            me = me.with(&account);
        }
        Ok(me)
    }

    /// What Kobo readers and reading apps ask for.
    pub fn apps(self: &Arc<Self>, req: &mut Req) -> Result<Res> {
        let parts = req.parts();
        let path: Vec<&str> = parts.iter().map(String::as_str).collect();
        match path.as_slice() {
            ["kobo", token, rest @ ..] => self.kobo(req, token, rest),
            ["opds", rest @ ..] => self.feeds(req, rest),
            _ => bail!(Status(404)),
        }
    }

    /// Everything else, for whoever is signed in or a guest.
    pub fn pages(self: &Arc<Self>, req: &mut Req, me: Option<&accounts::Me>) -> Result<Res> {
        if let Some(res) = asset(req, &pages::FILES)
            .or_else(|| asset(req, &reader::FILES))
            .or_else(|| asset(req, &reader::CHAPTER))
        {
            return Ok(res);
        }
        let parts = req.parts();
        let path: Vec<&str> = parts.iter().map(String::as_str).collect();
        match path.as_slice() {
            ["ajax", "book", uuid] | ["ajax", "book", uuid, _] => return self.companion(req, uuid),
            ["favicon.ico"] | ["static", "favicon.ico"] => {
                return Ok(
                    Res::new(200, "image/x-icon", ICON).with("Cache-Control", "public, max-age=604800")
                );
            }
            ["static", "generic_cover.jpg"] => return Ok(Res::new(200, "image/jpeg", files::NO_COVER)),
            ["robots.txt"] => return Ok(Res::text("User-agent: *\nDisallow: /\n")),
            _ => {}
        }
        let me = self.who(me)?.ok_or(Status(403))?;
        self.page_for(req, &me, &path)
    }

    /// What people see in a browser.
    fn page_for(self: &Arc<Self>, req: &mut Req, me: &Me, path: &[&str]) -> Result<Res> {
        use files::{Client, Which};
        match path {
            ["cover", id] => return self.cover(req, me, Which::Id(number(id)?), "og"),
            ["cover", id, size] => return self.cover(req, me, Which::Id(number(id)?), size),
            ["download", id, format, ..] if id.parse::<i64>().is_ok() => {
                return self.download(req, me, number(id)?, format, Client::Browser);
            }
            ["library", rest @ ..] => return self.library(req, me, rest),
            // The old reader's address ended in the format.
            ["read", id, format] if format.bytes().any(|b| b.is_ascii_lowercase()) => {
                return Ok(Res::redirect(format!("/read/{id}/{}", format.to_uppercase())));
            }
            ["read", rest @ ..] => return self.read(req, me, rest),
            _ => {}
        }
        match pages::moved(req, path) {
            Some(to) => Ok(Res::redirect(to)),
            None => bail!(Status(404)),
        }
    }

    /// Everything below /library.
    fn library(self: &Arc<Self>, req: &mut Req, me: &Me, path: &[&str]) -> Result<Res> {
        let post = req.is_post();
        match path {
            [] => self.list(req, me),
            ["fields"] => self.fields(req, me),
            ["by", kind] => self.names(me, kind),
            ["names", kind] => self.suggest(req, me, kind),
            ["shelves"] => self.shelves(me),
            ["shelf", id] => self.edit_shelf(req, me, if *id == "new" { 0 } else { number(id)? }),
            ["shelf", id, "delete"] if post => self.delete_shelf(me, number(id)?),
            ["shelf", id, what @ ("add" | "remove"), book] if post => {
                self.put(me, *what == "add", number(id)?, number(book)?)
            }
            ["add"] => self.upload(req, me),
            ["many"] if post => self.many(req, me),
            ["book", id] => self.book(me, number(id)?),
            ["book", id, "edit"] => self.editor(req, me, number(id)?),
            ["book", id, "find"] => self.find(req, me, number(id)?),
            ["book", id, "convert"] if post => self.convert_one(me, number(id)?),
            ["book", id, "delete"] if post => self.delete(me, number(id)?, None),
            ["book", id, "delete", kind] if post => self.delete(me, number(id)?, Some(kind)),
            ["book", id, what @ ("finished" | "favorite" | "archived")] if post => {
                let id = number(id)?;
                self.turn(me, what, &[id], None)?;
                Ok(Res::redirect(format!("/library/book/{id}")))
            }
            _ => bail!(Status(404)),
        }
    }

    /// Finished or not, a favourite or not, archived or not; `on`: which of
    /// them it should be, or the other than now.
    fn turn(&self, me: &Me, what: &str, books: &[i64], on: Option<bool>) -> Result<()> {
        let account = me.account.as_ref().filter(|_| !me.user.guest()).ok_or(Status(403))?;
        let mut changes = vec![];
        {
            let db = self.db()?;
            for id in books {
                let mut b = library::by_id(&db, me, *id)?.ok_or(Status(404))?;
                library::mark(&db, me, std::slice::from_mut(&mut b))?;
                let now = match what {
                    "finished" => b.read == 1,
                    "favorite" => b.favorite,
                    _ => b.archived,
                };
                let on = on.unwrap_or(!now);
                match what {
                    _ if on == now => continue,
                    "archived" => {
                        kobo::archive(&db, me.user.id, *id, on)?;
                        continue;
                    }
                    "finished" => kobo::read(&db, me, *id, Some(on))?,
                    _ => {}
                }
                let value = if on { true.into() } else { serde_json::Value::Null };
                changes.push(Change::new(&b.doc(), what, "", value));
            }
            db.commit()?;
        }
        crate::server().apply(account, &changes)
    }

    /// Hears what devices say: finished books are marked where Calibre-Web
    /// marks them.
    pub fn told(&self, me: &accounts::Me, news: &[Change]) -> Result<()> {
        let news: Vec<&Change> =
            news.iter().filter(|n| n.kind == "finished" && n.doc.starts_with("book:")).collect();
        let Some(me) = self.who(Some(me))?.filter(|m| !news.is_empty() && !m.user.guest()) else {
            return Ok(());
        };
        let db = self.db()?;
        for one in news {
            let sql = "SELECT id FROM books WHERE uuid = ?";
            let id = db.prepare_cached(sql)?.query_row([&one.doc[5..]], |r| r.get::<_, i64>(0)).optional()?;
            let Some(id) = id else { continue };
            // A book one may not see is none of this reader's business.
            if library::by_id(&db, &me, id)?.is_some() {
                kobo::read(&db, &me, id, Some(one.value == true))?;
            }
        }
        db.commit()
    }
}

const ICON: &[u8] = include_bytes!("../web/books.ico");

/// A number in an address, or 404.
pub fn number(text: &str) -> Result<i64> {
    text.parse().map_err(|_| Status(404).into())
}
/// Counts a download for whoever has an account.
fn count_download(db: &Db, me: &Me, book: i64) -> Result<()> {
    if me.user.guest() {
        return Ok(());
    }
    let known = "SELECT 1 FROM downloads WHERE user_id = ? AND book_id = ?";
    if !db.prepare_cached(known)?.exists([me.user.id, book])? {
        db.execute("INSERT INTO downloads (book_id, user_id) VALUES (?, ?)", params![book, me.user.id])?;
        db.commit()?;
    }
    Ok(())
}
