//! brenReader: feeds, books and comics in one small program.

pub mod address;
pub mod app;
pub mod archive;
pub mod book;
mod cmaps;
pub mod comic;
#[cfg(not(any(target_os = "ios", feature = "kobo")))]
mod curl;
pub mod db;
pub mod dom;
pub mod feeds;
mod fixed;
pub mod image;
#[cfg(target_os = "ios")]
mod ios;
pub mod jobs;
pub mod library;
pub mod lookup;
pub mod markdown;
pub mod markup;
pub mod mobi;
pub mod net;
pub mod opds;
pub mod pages;
pub mod readable;
pub mod sync;
pub mod ui;
#[cfg(feature = "kobo")]
pub mod web;
pub mod zip;
