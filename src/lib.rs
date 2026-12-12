//! B-Reader core. Dart sends `{"m": method, "a": args}` as JSON through
//! `br_call`; the reply is JSON, raw bytes or an error text (see `Reply`).

mod book;
mod comic;
mod db;
mod feeds;
mod html;
mod library;
mod lookup;
mod net;
mod opds;
mod pages;

use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, OnceLock, mpsc};

type Job = Box<dyn FnOnce() + Send>;

/// Request classes: quick calls, user actions, and pictures.
#[derive(Clone, Copy)]
enum Class {
    Quick,
    Action,
    Picture,
}

/// Background work for the user-action workers (it waits its turn).
pub(crate) fn submit(work: impl FnOnce() + Send + 'static) {
    enqueue(Class::Action, work);
}

/// Fixed workers per class keep bursts from creating hundreds of threads and
/// connections. Only pictures can be refused: a grid or article can ask for
/// far more than the workers fetch, and a refused picture is asked for again.
/// User actions and quick calls always wait their turn.
fn enqueue(class: Class, work: impl FnOnce() + Send + 'static) -> bool {
    enum Queue {
        Waits(mpsc::Sender<Job>),
        Refuses(mpsc::SyncSender<Job>),
    }
    static POOLS: OnceLock<[Mutex<Queue>; 3]> = OnceLock::new();
    let pools = POOLS.get_or_init(|| {
        [(2, None), (4, None), (4, Some(64))].map(|(workers, bound)| {
            let (queue, rx) = match bound {
                None => {
                    let (tx, rx) = mpsc::channel::<Job>();
                    (Queue::Waits(tx), rx)
                }
                Some(bound) => {
                    let (tx, rx) = mpsc::sync_channel::<Job>(bound);
                    (Queue::Refuses(tx), rx)
                }
            };
            let rx = Arc::new(Mutex::new(rx));
            for _ in 0..workers {
                let rx = rx.clone();
                std::thread::spawn(move || {
                    loop {
                        let job = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                        let Ok(job) = job else { break };
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
                    }
                });
            }
            Mutex::new(queue)
        })
    });
    match &*pools[class as usize]
        .lock()
        .unwrap_or_else(|e| e.into_inner())
    {
        Queue::Waits(tx) => tx.send(Box::new(work)).is_ok(),
        Queue::Refuses(tx) => tx.try_send(Box::new(work)).is_ok(),
    }
}

pub enum Reply {
    Json(Value),
    Bytes(Vec<u8>),
}

impl From<Value> for Reply {
    fn from(v: Value) -> Self {
        Reply::Json(v)
    }
}

pub type Callback = extern "C" fn(task: u64, ptr: *mut u8, len: usize);

/// Runs one request on the worker pool and answers through `cb` with a buffer
/// whose last byte says what precedes it: 0 JSON, 1 error text, 2 raw bytes.
/// The receiver hands the buffer back to `br_free`.
///
/// # Safety
/// `ptr` must point to `len` readable bytes for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn br_call(task: u64, cb: Callback, ptr: *const u8, len: usize) {
    // Parse once while the caller still owns the buffer. The queued value
    // owns all strings, so the worker never borrows foreign memory.
    let request = serde_json::from_slice::<Value>(unsafe { std::slice::from_raw_parts(ptr, len) });
    // Quick calls (settings, lists, positions, pages) keep two workers of
    // their own while servers, imports and pictures occupy the others.
    let request = request.map_err(|_| "invalid request");
    let class = match &request {
        Ok(v) => match v["m"].as_str() {
            Some("image" | "book_cover") => Class::Picture,
            Some(
                "feeds_login" | "feeds_sync" | "feeds_push" | "feeds_subscribe" | "feed_edit"
                | "feed_unsubscribe" | "library_sync" | "book_download" | "book_import"
                | "book_open" | "flow_search" | "marks_export" | "lookup",
            ) => Class::Action,
            Some("article") if v["a"]["full"] == true => Class::Action,
            _ => Class::Quick,
        },
        Err(_) => Class::Quick,
    };
    if !enqueue(class, move || {
        let result = std::panic::catch_unwind(|| handle(request.map_err(anyhow::Error::msg)?))
            .unwrap_or_else(|_| Err(anyhow!("internal error")));
        answer(task, cb, result);
    }) {
        answer(task, cb, Err(anyhow!("the reader is busy; try again")));
    }
}

fn answer(task: u64, cb: Callback, result: Result<Reply>) {
    let mut out = match result {
        Ok(Reply::Json(v)) => {
            let mut b = serde_json::to_vec(&v).unwrap_or_default();
            b.push(0);
            b
        }
        Ok(Reply::Bytes(mut b)) => {
            b.push(2);
            b
        }
        Err(e) => {
            let mut b = format!("{e:#}").into_bytes();
            b.push(1);
            b
        }
    };
    out.shrink_to_fit();
    let boxed = out.into_boxed_slice();
    let len = boxed.len();
    cb(task, Box::into_raw(boxed) as *mut u8, len);
}

/// # Safety
/// `ptr` and `len` must be a buffer passed to the callback of `br_call`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn br_free(ptr: *mut u8, len: usize) {
    drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) });
}

fn handle(v: Value) -> Result<Reply> {
    let method = v["m"].as_str().context("no method")?;
    call(method, &v["a"])
}

pub(crate) fn text<'a>(a: &'a Value, key: &str) -> Result<&'a str> {
    a[key].as_str().with_context(|| format!("missing {key}"))
}

pub(crate) fn int(a: &Value, key: &str) -> Result<i64> {
    a[key].as_i64().with_context(|| format!("missing {key}"))
}

pub fn call(method: &str, a: &Value) -> Result<Reply> {
    Ok(match method {
        "init" => {
            db::init(text(a, "data")?, text(a, "cache")?)?;
            json!({}).into()
        }
        "setting_get" => json!(db::setting(text(a, "key")?)).into(),
        "setting_set" => {
            db::set_setting(text(a, "key")?, text(a, "value")?)?;
            json!({}).into()
        }
        "search" => db::search(text(a, "q")?)?.into(),
        "image" => Reply::Bytes(library::image(text(a, "url")?)?),
        "lookup" => lookup::lookup(text(a, "q")?)?.into(),

        "feeds_login" => {
            feeds::login(text(a, "url")?, text(a, "user")?, text(a, "password")?)?.into()
        }
        "feeds_logout" => feeds::logout()?.into(),
        "feeds_sync" => feeds::sync()?.into(),
        "feeds_push" => feeds::push()?.into(),
        "feeds_list" => feeds::list()?.into(),
        "feeds_subscribe" => {
            feeds::subscribe(text(a, "url")?, a["category"].as_str().unwrap_or(""))?.into()
        }
        "feed_edit" => feeds::edit_feed(a)?.into(),
        "feed_unsubscribe" => feeds::unsubscribe(text(a, "id")?)?.into(),
        "articles" => feeds::articles(a)?.into(),
        "article" => feeds::article(int(a, "id")?, a["full"].as_bool().unwrap_or(false))?.into(),
        "article_mark" => feeds::mark(a)?.into(),
        "articles_read_all" => feeds::read_all(a)?.into(),

        "library_sync" => opds::sync()?.into(),
        "books" => library::books(a)?.into(),
        "book_import" => library::import(text(a, "path")?)?.into(),
        "book_download" => opds::download(int(a, "id")?)?.into(),
        "book_progress" => opds::progress(int(a, "id")?).into(),
        "book_remove" => library::remove(int(a, "id")?)?.into(),
        "book_cover" => Reply::Bytes(library::cover(int(a, "id")?)?),
        "book_position" => library::set_position(a)?.into(),
        "book_finished" => {
            library::set_finished(int(a, "id")?, a["finished"].as_bool().unwrap_or(true))?.into()
        }
        "book_open" => library::open(int(a, "id")?)?.into(),

        "marks" => library::marks(a["doc"].as_str())?.into(),
        "mark_add" => library::mark_add(a)?.into(),
        "mark_note" => library::mark_note(int(a, "id")?, text(a, "note")?)?.into(),
        "mark_pos" => library::mark_pos(a)?.into(),
        "mark_delete" => library::mark_delete(int(a, "id")?)?.into(),
        "marks_export" => library::export(text(a, "dir")?)?.into(),

        "flow_chapter" => book::chapter(int(a, "h")?, int(a, "i")? as usize)?.into(),
        "flow_resource" => Reply::Bytes(book::resource(int(a, "h")?, text(a, "path")?)?),
        "flow_search" => book::search(int(a, "h")?, text(a, "q")?)?.into(),
        "flow_close" => book::close(int(a, "h")?).into(),

        "pages_render" => pages::render(a)?,
        "pages_text" => pages::text(int(a, "h")?, int(a, "page")? as i32)?.into(),
        "pages_search" => pages::search(a)?.into(),
        "pages_close" => pages::close(int(a, "h")?)?.into(),

        "comic_page" => Reply::Bytes(comic::page(int(a, "h")?, int(a, "i")? as usize)?),
        "comic_close" => comic::close(int(a, "h")?).into(),
        _ => return Err(anyhow!("unknown method {method}")),
    })
}
