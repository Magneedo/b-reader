//! The feeds in the web app. For now only what the rest of the program calls.

use anyhow::Result;

use crate::accounts::Me;
use crate::http::{Req, Res};
use crate::web::{self, At};

/// "/feeds…"
pub fn serve(_req: &mut Req, me: Option<&Me>) -> Result<Res> {
    Ok(web::page(me, At::Feeds, "Feeds", &web::empty("rss-feed", "The feeds come here.")))
}

/// The feeds' part of the settings: sections as `<section class="box">`.
pub fn section(_me: &Me) -> Result<String> {
    Ok(String::new())
}

/// Articles for the search page, as `<li>` in its list.
pub fn found(_me: Option<&Me>, _words: &str, _most: i64) -> Result<String> {
    Ok(String::new())
}

/// Makes a place for the feeds of a new account and tells its folder.
pub fn add(_name: &str, _word: &str) -> Result<Option<String>> {
    Ok(None)
}

/// Deletes the feeds of an account.
pub fn remove(_name: &str) -> Result<()> {
    Ok(())
}
