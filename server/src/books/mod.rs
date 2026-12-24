//! The library: pages to browse, read and edit it, catalogues for reading apps
//! (OPDS) and the sync of Kobo readers.
//!
//! The library is Calibre's, and `app.db` beside it is what Calibre-Web kept:
//! accounts, shelves and reading states. Both stay as they were, so the old
//! program could go on at any time.

mod accounts;
mod admin;
mod audio;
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
mod opds;
mod opf;
mod pages;
mod pdf;
mod people;
mod pictures;
mod reader;
mod search;
mod shelves;
mod tags;

use std::collections::HashMap;
use std::ops::Deref;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use anyhow::{Context, Result, bail};
use rusqlite::functions::FunctionFlags;
use rusqlite::types::Value;
use rusqlite::{Connection, params};

use crate::http::{App, Req, Res, Status};
use crate::session::Keeper;
use crate::{db, util};
use people::User;

pub struct Books {
    /// Calibre's library.
    library: PathBuf,
    /// Ours: small covers, temporary files.
    cache: PathBuf,
    config: PathBuf,
    open: Mutex<Open>,
    set: RwLock<Arc<Settings>>,
    keeper: Keeper,
    /// Name and password pairs that were right, as sums.
    known: Mutex<Vec<String>>,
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

fn open(config: &Path, library: &Path) -> Result<Open> {
    let db = db::open(&config.join("app.db"))?;
    let path = library.join("metadata.db");
    let info = std::fs::metadata(&path).with_context(|| format!("cannot open {}", path.display()))?;
    db.execute("ATTACH DATABASE ? AS lib", [path.to_str().context("odd path")?])?;
    // The library may be copied over while we run, so it is neither mapped nor
    // given a write-ahead log.
    db.execute_batch("PRAGMA lib.mmap_size = 0; PRAGMA lib.synchronous = NORMAL;")?;
    let (pure, any) = (FunctionFlags::SQLITE_DETERMINISTIC, FunctionFlags::empty());
    db.create_scalar_function("plain", 1, pure, |c| Ok(c.get_raw(0).as_str_or_null()?.map(library::plain)))?;
    // Calibre's triggers call these two.
    db.create_scalar_function("uuid4", 0, any, |_| Ok(uuid4()))?;
    db.create_scalar_function("title_sort", 1, pure, |c| Ok(c.get::<Option<String>>(0)?))?;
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
            w.chars().flat_map(|c| [Some('\\').filter(|_| !c.is_alphanumeric()), Some(c)]).flatten().collect()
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
    pub fn load(library: &Path, config: &Path, cache: &Path) -> Result<Books> {
        std::fs::create_dir_all(cache).with_context(|| format!("cannot write to {}", cache.display()))?;
        let (library, config, cache) = (library.to_path_buf(), config.to_path_buf(), cache.to_path_buf());
        let open = open(&config, &library)?;
        let set = Arc::new(Settings::load(&open.db)?);
        let keeper = Keeper::load(&cache)?;
        let books = Books {
            library,
            cache,
            config,
            open: Mutex::new(open),
            set: RwLock::new(set),
            keeper,
            known: Mutex::default(),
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
            *held = open(&self.config, &self.library)?;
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

    /// Who sent the request, from its session cookie. None: somebody must log
    /// in first.
    fn visitor(&self, req: &Req) -> Result<Option<Me>> {
        let set = self.settings();
        let db = self.db()?;
        let session = req.cookie("books").and_then(|c| self.keeper.open(c));
        if let Some((id, mark)) = session.as_deref().and_then(|s| s.split_once(' '))
            && let Some(user) = people::user(&db, id.parse().unwrap_or(0))?
            && user.mark() == mark
        {
            return Ok(Some(Me::new(user, set)));
        }
        let mut guest = people::guest(&db, &set)?;
        if let Some(user) = &mut guest {
            let views = req.cookie("views").and_then(|v| serde_json::from_str(&util::decode(v)).ok());
            user.views = views.unwrap_or_default();
        }
        Ok(guest.map(|u| Me::new(u, set)))
    }

    /// Who sent the request, from the Kobo's key in its address.
    fn device(&self, token: &str) -> Result<Me> {
        let db = self.db()?;
        let sql = "SELECT user_id FROM remote_auth_token WHERE auth_token = ? AND token_type = 1";
        let id = db.prepare_cached(sql)?.query_row([token], |r| r.get::<_, i64>(0));
        let user = id.ok().map(|id| people::user(&db, id)).transpose()?.flatten();
        let mut me = Me::new(user.ok_or(Status(401))?, self.settings());
        me.token = token.to_string();
        Ok(me)
    }

    fn route(self: &Arc<Self>, req: &mut Req) -> Result<Res> {
        if let Some(res) = crate::http::asset(req, &pages::FILES) {
            return Ok(res);
        }
        let parts = req.parts();
        let path: Vec<&str> = parts.iter().map(String::as_str).collect();
        match path.as_slice() {
            ["kobo", token, rest @ ..] => return self.kobo(req, token, rest),
            ["opds", rest @ ..] => return self.feeds(req, rest),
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
        // A form on another site must not act for our visitors.
        if req.is_post() && !req.own() {
            bail!(Status(403));
        }
        let me = self.visitor(req)?;
        match path.as_slice() {
            ["login"] => return self.login(req, me.as_ref()),
            ["logout"] => return Ok(self.logout(req)),
            ["register"] => return self.register(req),
            _ => {}
        }
        let wrong = match &me {
            Some(me) => match self.pages(req, me, &path) {
                Err(e) => e,
                done => return done,
            },
            None => Status(403).into(),
        };
        let status = wrong.downcast_ref::<Status>().map_or(500, |s| s.0);
        match me {
            // Perhaps an account may do more.
            _ if status == 403 && me.as_ref().is_none_or(|m| m.user.guest()) => {
                let next = if req.is_post() { "/".into() } else { format!("{}?{}", req.raw, req.query) };
                Ok(Res::redirect(format!("/login?next={}", util::encode(next.trim_end_matches('?')))))
            }
            Some(me) if matches!(status, 400 | 403 | 404) => self.wrong(req, &me, status),
            _ => Err(wrong),
        }
    }

    /// What people see in a browser.
    fn pages(self: &Arc<Self>, req: &mut Req, me: &Me, path: &[&str]) -> Result<Res> {
        use files::{Client, Which};
        let post = || if req.is_post() { Ok(()) } else { Err(Status(405)) };
        match path {
            ["cover", id] => return self.cover(req, me, Which::Id(number(id)?), "og"),
            ["cover", id, size] => return self.cover(req, me, Which::Id(number(id)?), size),
            ["download", id, format, ..] if id.parse::<i64>().is_ok() => {
                return self.download(req, me, number(id)?, format, Client::Browser);
            }
            ["book", id] => return self.book(req, me, number(id)?),
            ["shelf", rest @ ..] => return self.shelf(req, me, rest),
            ["simpleshelf", id] => return Ok(Res::redirect(format!("/shelf/{}", number(id)?))),
            ["me"] => return self.profile(req, me),
            ["admin"] => return self.admin(req, me),
            ["admin", "view" | "viewconfig" | "config" | "usertable" | "dbconfig"] => {
                return Ok(Res::redirect("/admin"));
            }
            ["admin", "user", "new"] => return self.account(req, me, 0),
            ["admin", "user", id] => return self.account(req, me, number(id)?),
            ["admin", "user", id, "delete"] => {
                post()?;
                return self.delete_account(me, number(id)?);
            }
            ["admin", "book", id] => return self.editor(req, me, number(id)?),
            ["admin", "book", id, "find"] => return self.find(req, me, number(id)?),
            ["admin", "book", "convert", id] => {
                post()?;
                return self.convert_one(me, number(id)?);
            }
            ["delete", id] => {
                post()?;
                return self.delete(me, number(id)?, None);
            }
            ["delete", id, kind] => {
                post()?;
                return self.delete(me, number(id)?, Some(kind));
            }
            ["ajax", "mergebooks"] => {
                post()?;
                return self.merge(req, me);
            }
            ["upload"] => return self.upload(req, me),
            ["stats"] => return self.numbers(req, me),
            ["tasks"] => return self.tasks(req, me),
            ["kobo_auth", "generate_auth_token", user] => return self.tie(req, me, "make", Some(user)),
            ["kobo_auth", "deleteauthtoken", user] => return self.tie(req, me, "drop", Some(user)),
            ["ajax", "fullsync"] => return self.tie(req, me, "again", None),
            ["ajax", "fullsync", user] => return self.tie(req, me, "again", Some(user)),
            ["ajax", what @ ("toggleread" | "togglearchived"), id] => {
                post()?;
                return self.toggle(req, me, what, number(id)?);
            }
            [one] => {
                if let Some(kind) = one.strip_prefix("get_").and_then(|k| k.strip_suffix("_json")) {
                    return self.suggest(req, me, kind);
                }
                if let Some(group) = library::Group::of(one) {
                    return self.names(req, me, group);
                }
            }
            _ => {}
        }
        self.browse(req, me, path)
    }

    /// Read or not, archived or not.
    fn toggle(&self, req: &Req, me: &Me, what: &str, id: i64) -> Result<Res> {
        if me.user.guest() {
            bail!(Status(403));
        }
        let db = self.db()?;
        let mut book = library::by_id(&db, me, id)?.ok_or(Status(404))?;
        if what == "toggleread" {
            kobo::read(&db, me, id, None)?;
        } else {
            library::mark(&db, me, std::slice::from_mut(&mut book))?;
            kobo::archive(&db, me.user.id, id, !book.archived)?;
        }
        db.commit()?;
        // Scripts ask like this; people come from a form.
        if req.header("x-requested-with") == Some("XMLHttpRequest") {
            return Ok(Res::text(""));
        }
        Ok(Res::redirect(format!("/book/{id}")))
    }
}

const ICON: &[u8] = include_bytes!("../web/books.ico");

/// A number in an address, or 404.
pub fn number(text: &str) -> Result<i64> {
    text.parse().map_err(|_| Status(404).into())
}

impl App for Arc<Books> {
    fn serve(&self, req: &mut Req) -> Result<Res> {
        self.route(req)
    }
}

/// Counts a download for whoever has an account.
fn count_download(db: &Connection, me: &Me, book: i64) -> Result<()> {
    if me.user.guest() {
        return Ok(());
    }
    let known = "SELECT 1 FROM downloads WHERE user_id = ? AND book_id = ?";
    if !db.prepare_cached(known)?.exists([me.user.id, book])? {
        db.execute("INSERT INTO downloads (book_id, user_id) VALUES (?, ?)", params![book, me.user.id])?;
    }
    Ok(())
}
