//! The Library page.

use std::collections::HashMap;

use super::feeds::dialog_id;
use super::*;
use crate::image::Fit;
use crate::library::{self as core, Row, Show, Sort};
use crate::opds;

pub const KEYS: [(&str, &str); 3] = [
    ("Arrows, Enter", "Choose and open a book"),
    ("x", "Book details and actions"),
    ("r", "Sync with the book server"),
];

const SHOWS: [(Show, &str); 5] = [
    (Show::All, "All"),
    (Show::Reading, "Reading"),
    (Show::Finished, "Finished"),
    (Show::Favorites, "Favorites"),
    (Show::Offline, "Offline"),
];
const SORTS: [(Sort, &str); 4] = [
    (Sort::Recent, "Recently read"),
    (Sort::Title, "Title"),
    (Sort::Author, "Author"),
    (Sort::Series, "Series"),
];

const GAP: f32 = 12.0;

#[derive(Default)]
pub struct Page {
    books: Vec<Row>,
    show: usize,
    sort: usize,
    query: Field,
    syncing: bool,
    started: bool,
    /// Books being downloaded, and whether they open afterwards.
    downloads: HashMap<i64, bool>,
    details: Option<Row>,
}

impl Page {
    pub fn load(&mut self) {
        let (show, sort) = (SHOWS[self.show].0, SORTS[self.sort].0);
        if let Ok(books) = core::books(show, sort, &self.query.text) {
            self.books = books;
        }
    }
}

fn when(time: i64) -> String {
    match (db::now() - time) / 86_400 {
        i64::MIN..=0 => "today".into(),
        1 => "yesterday".into(),
        days @ 2..30 => format!("{days} days ago"),
        _ => day(time),
    }
}

const NONE: &str = if PAPER {
    "No books yet. Sign in to your server in Settings."
} else {
    "No books yet. Set your book server in Settings, or add a file."
};

/// "all 12 books", or that some could not be read.
pub fn synced(result: Result<usize>) -> String {
    match result {
        Ok(count) => format!("{count} books on the server"),
        Err(e) => format!("Library sync failed: {e}"),
    }
}

impl App {
    /// Copies the server's catalog. Quiet: at launch, when none may be set.
    pub(super) fn sync_library(&mut self, quiet: bool) {
        self.sync_in(0.0);
        if self.library.syncing {
            return;
        }
        if db::setting("opds_url").unwrap_or_default().is_empty() {
            if !quiet {
                self.say("Set the book server in Settings first.");
            }
            return;
        }
        self.library.syncing = true;
        action(opds::sync, move |app, result| {
            app.library.syncing = false;
            if !quiet {
                app.say(synced(result));
            }
            app.library.load();
        });
    }

    fn download(&mut self, id: i64, open: bool) {
        if self.library.downloads.insert(id, open).is_some() {
            return;
        }
        action(
            move || opds::download(id),
            move |app, result| {
                let open = app.library.downloads.remove(&id).unwrap_or(false);
                app.library.load();
                match result {
                    Ok(()) if open => app.open_book(id, None),
                    Ok(()) => {}
                    Err(e) => app.say(format!("Download failed: {e}")),
                }
            },
        );
    }

    fn read(&mut self, book: &Row) {
        match book.format.is_empty() {
            true => self.download(book.id, true),
            false => self.open_book(book.id, None),
        }
    }

    pub(super) fn library_page(&mut self, ui: &mut Ui, mut r: Rect) {
        if !std::mem::replace(&mut self.library.started, true) {
            self.sync_library(true);
        }
        let used = self.library_bar(ui, r.inset(12.0, 12.0));
        r.cut_top(used + 20.0);
        let page = &self.library;
        if page.books.is_empty() {
            let text = if !page.query.text.is_empty() || page.show != 0 {
                "No books match."
            } else {
                NONE
            };
            ui.empty(r, icons::MENU_BOOK, text);
        }
        self.grid(ui, r);
        self.book_details(ui);
    }

    fn library_bar(&mut self, ui: &mut Ui, r: Rect) -> f32 {
        let mut wrap = Wrap::new(r, 46.0);
        let page = &mut self.library;
        let look = FieldLook {
            hint: "Search books",
            icon: Some(icons::SEARCH),
            ..Default::default()
        };
        let place = wrap.place(260.0f32.min(r.w));
        if ui.field(ui.id("query"), place, &mut page.query, look) == Some(Typed::Changed) {
            page.load();
            ui.set_offset(ui.id("grid"), 0.0);
        }
        let options = SHOWS.map(|s| ('\0', s.1));
        let place = wrap.place(400.0f32.min(r.w)).inset(0.0, 3.0);
        if let Some(i) = ui.segments(place, &options, page.show) {
            page.show = i;
            page.load();
            ui.again();
        }
        let place = wrap.place(40.0);
        if ui.icon_button(place, icons::SORT, "Sort") {
            let items = SORTS.iter().enumerate().map(|(value, s)| MenuItem {
                icon: '\0',
                label: s.1.into(),
                value,
            });
            ui.menu(ui.id("sort"), place, items.collect(), Some(page.sort));
        }
        if let Some(i) = ui.chosen(ui.id("sort")) {
            page.sort = i;
            page.load();
            ui.again();
        }
        if !PAPER && ui.icon_button(wrap.place(40.0), icons::NOTE_ADD, "Add files") {
            self.pick_files(ui, false);
        }
        if !ui.phone && !PAPER {
            let tip = "Add a folder of pictures as a comic";
            if ui.icon_button(wrap.place(40.0), icons::CREATE_NEW_FOLDER, tip) {
                self.pick_files(ui, true);
            }
        }
        let place = wrap.place(40.0);
        if self.library.syncing {
            ui.busy(place);
        } else if ui.icon_button(place, icons::SYNC, "Sync with the book server (r)") {
            self.sync_library(false);
            ui.again();
        }
        wrap.bottom() - r.y
    }

    fn grid(&mut self, ui: &mut Ui, r: Rect) {
        let inner = r.w - 2.0 * GAP;
        let across = ((inner + GAP) / (170.0 + GAP)).ceil().max(1.0);
        let width = (inner - (across - 1.0) * GAP) / across;
        let cover = (width - 12.0) * 1.5;
        let height = cover + 68.0;
        let count = self.library.books.len();
        let rows = count.div_ceil(across as usize);
        let all = rows as f32 * (height + GAP) + 16.0;
        if !self.library.downloads.is_empty() {
            ui.wake_at(ui.now + 0.25);
        }
        let mut open = None;
        ui.scroll(ui.id("grid"), r, all, |ui, place| {
            // One row more on both sides, for the arrow keys to go to.
            let from = ((r.y - place.y) / (height + GAP)).floor() - 1.0;
            let to = ((r.bottom() - place.y) / (height + GAP)).ceil() + 1.0;
            let from = from.max(0.0) as usize * across as usize;
            for i in from..(to as usize * across as usize).min(count) {
                let (x, y) = (i % across as usize, i / across as usize);
                let tile = rect(
                    place.x + GAP + x as f32 * (width + GAP),
                    place.y + 4.0 + y as f32 * (height + GAP),
                    width,
                    height,
                );
                if self.book_tile(ui, tile, i, cover) {
                    open = Some(i);
                }
            }
        });
        if let Some(i) = open {
            let book = self.library.books[i].clone();
            self.read(&book);
            ui.again();
        }
    }

    fn book_tile(&mut self, ui: &mut Ui, r: Rect, i: usize, cover: f32) -> bool {
        let book = self.library.books[i].clone();
        let id = ui.id(("book", book.id));
        let tap = ui.tap(id, r);
        if tap.secondary || ui.focused() == Some(id) && ui.pressed(Key::Char('x')) {
            self.library.details = Some(book.clone());
            ui.again();
        }
        if !ui.sees(r) {
            return tap.clicked;
        }
        if tap.focused {
            ui.fill(r, 12.0, ACCENT);
        } else if tap.over || tap.down {
            ui.fill(r, 12.0, HOVER);
        }
        let mut inside = r.inset(6.0, 6.0);
        let place = ui.snap(inside.cut_top(cover));
        self.cover(ui, place, &book);
        ui.say(r, &book.title);
        if let Some(open) = self.library.downloads.get(&book.id) {
            let _ = open;
            ui.fill(place, 12.0, BACK & 0xffffff | 0xb3000000);
            match opds::progress(book.id) {
                Some((got, total)) if total > 0 => {
                    let bar = place.center(place.w - 32.0, 6.0);
                    ui.progress(bar, got as f32 / total as f32);
                }
                _ => ui.busy(place),
            }
        } else if book.format.is_empty() {
            let badge = rect(place.right() - 36.0, place.y + 8.0, 28.0, 28.0);
            ui.fill(badge, 14.0, BACK);
            ui.icon(badge, icons::CLOUD_DOWNLOAD, 16.0, TEXT);
            ui.say(badge, "Not downloaded");
        }
        if book.finished {
            let badge = rect(place.x + 8.0, place.y + 8.0, 28.0, 28.0);
            ui.fill(badge, 14.0, ACCENT);
            ui.icon(badge, icons::DONE, 16.0, TEXT);
            ui.say(badge, "Finished");
        } else if book.progress > 0.0 {
            let bar = rect(place.x + 10.0, place.bottom() - 11.0, place.w - 20.0, 4.0);
            ui.fill(bar, 2.0, LINE);
            let read = rect(bar.x, bar.y, bar.w * book.progress as f32, 4.0);
            ui.fill(read, 2.0, STRONG);
        }
        ui.border(place, 12.0, LINE, BORDER);
        inside.cut_top(6.0);
        let shape = Shape {
            lines: 2,
            line_height: 1.2,
            ..Shape::new(inside.w)
        };
        let run = Run::new(book.title.len(), Style::new(14.0).bold(), TEXT);
        let title = ui.fonts.layout(&book.title, &[run], shape);
        ui.draw(&title, inside.x, inside.y);
        inside.cut_top(title.height + 1.0);
        let more = if tap.focused { TEXT } else { DIM };
        ui.label(inside.cut_top(17.0), &book.author, Style::new(12.0), more);
        tap.clicked
    }

    fn cover(&mut self, ui: &mut Ui, r: Rect, book: &Row) {
        let (w, h) = ui.pixels(r);
        let id = book.id;
        let name = format!("cover {id}");
        let load = move || core::cover(id);
        match self.pictures.get(&name, Fit::Cover(w, h), load) {
            Some(picture) => ui.picture(r, 12.0, &picture),
            None => {
                ui.coming |= !self.pictures.failed(&name, Fit::Cover(w, h));
                let inside = r.inset(10.0, 10.0);
                let shape = Shape {
                    lines: 5,
                    align: Align::Center,
                    ..Shape::new(inside.w)
                };
                let run = Run::new(book.title.len(), Style::new(14.0), DIM);
                let title = ui.fonts.layout(&book.title, &[run], shape);
                ui.draw(&title, inside.x, r.y + (r.h - title.height) / 2.0);
            }
        }
    }

    fn book_details(&mut self, ui: &mut Ui) {
        let Some(book) = self.library.details.take() else {
            return;
        };
        let here = !book.format.is_empty();
        let mut close = false;
        close |= ui.sheet(dialog_id("book"), 560.0, |ui, r| {
            let mut c = Column::new(r);
            c.y += ui.title(c.rest(), &book.title) + 2.0;
            let style = Style::new(14.0);
            let about = [&book.author, &book.series, &book.format.to_uppercase()];
            let about: Vec<&str> = about.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect();
            c.y += ui.paragraph(c.rest(), &about.join(" · "), style, DIM, 3);
            if book.finished || book.opened > 0 {
                let mut state = match book.finished {
                    true => "Finished".to_string(),
                    false => format!("{}% read", (book.progress * 100.0).floor()),
                };
                if book.opened > 0 {
                    state += &format!(" · last opened {}", when(book.opened));
                }
                c.y += ui.paragraph(c.rest(), &state, style, DIM, 1);
            }
            if !book.description.is_empty() {
                c.y += 12.0;
                c.y += ui.paragraph(c.rest(), &book.description, style, TEXT, usize::MAX);
            }
            c.y += 14.0;
            let mut wrap = Wrap::new(c.rest(), 40.0);
            let label = if here { "Read" } else { "Download and read" };
            if wrap.buttons(ui, &[label], Kind_::Filled).is_some() {
                close = true;
                self.read(&book);
            }
            if !here && wrap.buttons(ui, &["Download"], Kind_::Outlined).is_some() {
                close = true;
                self.download(book.id, false);
            }
            let label = match book.finished {
                true => "Mark as not finished",
                false => "Mark as finished",
            };
            if wrap.buttons(ui, &[label], Kind_::Outlined).is_some() {
                close = true;
                let (id, finished) = (book.id, !book.finished);
                self.change_book(move || core::set_finished(id, finished));
            }
            let label = match book.favorite {
                true => "Remove from favorites",
                false => "Add to favorites",
            };
            if wrap.buttons(ui, &[label], Kind_::Outlined).is_some() {
                close = true;
                let (id, favorite) = (book.id, !book.favorite);
                self.change_book(move || core::set_favorite(id, favorite));
            }
            if here {
                let label = match book.remote {
                    true => "Remove download",
                    false => "Remove from library",
                };
                if wrap.buttons(ui, &[label], Kind_::Outlined).is_some() {
                    if book.remote {
                        close = true;
                        self.remove(&book);
                    } else {
                        // On iOS the file is brenReader's own copy and goes too.
                        let what = match ui.phone {
                            true => "brenReader deletes its copy of the file.",
                            false => "The file itself is not deleted; its highlights and notes are kept for export.",
                        };
                        let text = format!("Remove “{}” from the library? {what}", book.title);
                        ui.ask(dialog_id("remove"), &text, "Remove");
                    }
                }
            }
            wrap.bottom() - r.y
        });
        if ui.chosen(dialog_id("remove")).is_some() {
            close = true;
            self.remove(&book);
        }
        if close {
            ui.again();
        } else {
            self.library.details = Some(book);
        }
    }

    fn remove(&mut self, book: &Row) {
        let id = book.id;
        self.pictures.forget(&format!("cover {id}"));
        self.change_book(move || core::remove(id));
    }

    fn change_book(&mut self, work: impl FnOnce() -> Result<()> + Send + 'static) {
        action(work, |app, result| {
            if let Err(e) = result {
                app.say(e);
            }
            app.library.load();
            app.sync_in(3.0);
        });
    }

    pub(super) fn library_keys(&mut self, ui: &mut Ui) {
        if ui.pressed(Key::Char('r')) {
            self.sync_library(false);
            ui.again();
        }
    }
}
