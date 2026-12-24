//! B-Reader Server: books and feeds in one place, for browsers, the B-Reader
//! apps, Kobo readers and whatever speaks OPDS, Google Reader or Fever.
//!
//!     b-reader-server <data folder> [<address>]
//!
//! Without an address the socket comes from systemd, or else it is
//! 127.0.0.1:8087. In the data folder are
//!
//!     library/    a Calibre library
//!     books/      accounts, shelves and reading states, as Calibre-Web keeps them
//!     feeds/      feeds and articles, as FreshRSS keeps them
//!     cache/      small covers and the like; may be deleted

mod accounts;
mod books;
mod clean;
mod client;
mod db;
mod dom;
mod feeds;
mod html;
mod http;
mod select;
mod session;
mod sync;
mod text;
mod time;
mod util;
mod zip;

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};

use crate::http::{App, Req, Res};

struct Server {
    books: Arc<books::Books>,
    feeds: &'static feeds::Rss,
}

impl App for Server {
    fn serve(&self, req: &mut Req) -> Result<Res> {
        match req.path.as_str() {
            "/i" | "/i/" | "/f.php" => self.feeds.serve(req),
            path if path.starts_with("/api/") => self.feeds.serve(req),
            _ => self.books.serve(req),
        }
    }

    /// The feeds want their rounds.
    fn may_rest(&self) -> bool {
        false
    }
}

fn run(args: &[String]) -> Result<()> {
    let data = Path::new(args.first().context("usage: b-reader-server <data folder> [<address>]")?);
    util::step_down(data)?;
    let books = books::Books::load(&data.join("library"), &data.join("books"), &data.join("cache"))?;
    let feeds = feeds::start(&data.join("feeds"))?;
    let given = args.get(1).map(String::as_str);
    let usual = std::env::var_os("LISTEN_FDS").is_none().then_some("127.0.0.1:8087");
    http::run(Server { books: Arc::new(books), feeds }, given.or(usual))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(&args) {
        eprintln!("<3>{e:#}");
        std::process::exit(1);
    }
}
