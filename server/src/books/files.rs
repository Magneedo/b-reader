//! The files of the library: books to download, covers, and KEPUBs made of
//! EPUBs in the background.

use std::fs::File;
use std::io::{Read, Seek, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Context, Result};
use rusqlite::params;

use super::library::{self, Book, Column, Format, What};
use super::pictures::Picture;
use super::{Books, Me, kepub, opf, people};
use crate::http::{self, Req, Res, Status};
use crate::util;
use crate::zip::{Writer, Zip};

/// File types by extension. Reading apps and Kobos know the books by these.
const TYPES: [(&str, &str); 30] = [
    ("azw", "application/x-mobipocket-ebook"),
    ("azw3", "application/x-mobipocket-ebook"),
    ("cb7", "application/x-7z-compressed"),
    ("cbr", "application/x-cbr"),
    ("cbt", "application/x-tar"),
    ("cbz", "application/x-cbz"),
    ("djv", "image/vnd.djvu"),
    ("djvu", "image/vnd.djvu"),
    ("doc", "application/msword"),
    ("docx", "application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
    ("epub", "application/epub+zip"),
    ("fb2", "application/fb2+zip"),
    ("flac", "audio/x-flac"),
    ("html", "text/html"),
    ("kepub", "application/epub+zip"),
    ("lit", "application/x-ms-reader"),
    ("m4a", "audio/x-m4a"),
    ("m4b", "audio/x-m4a"),
    ("md", "text/markdown"),
    ("mobi", "application/x-mobipocket-ebook"),
    ("mp3", "audio/mpeg"),
    ("mp4", "video/mp4"),
    ("odt", "application/vnd.oasis.opendocument.text"),
    ("ogg", "audio/ogg"),
    ("opus", "audio/ogg"),
    ("pdf", "application/pdf"),
    ("prc", "application/octet-stream"),
    ("rtf", "text/rtf"),
    ("txt", "text/plain"),
    ("wav", "audio/x-wav"),
];

pub fn mime(kind: &str) -> &'static str {
    TYPES.iter().find(|t| t.0.eq_ignore_ascii_case(kind)).map_or("application/octet-stream", |t| t.1)
}

/// For books without a cover.
pub const NO_COVER: &[u8] = include_bytes!("../web/cover.jpg");

/// Small covers: name in the address, width in pixels.
const SIZES: [(&str, usize); 3] = [("sm", 180), ("md", 360), ("lg", 720)];

pub enum Which<'a> {
    Id(i64),
    Uuid(&'a str),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Client {
    Browser,
    Kobo,
}

/// Something done in the background.
#[derive(Clone)]
pub struct Job {
    pub book: i64,
    pub title: String,
    /// Empty while it waits or runs, then "done" or what went wrong.
    pub end: String,
}

impl Books {
    /// A place in the library. None for a path that leads out of it.
    pub fn place(&self, relative: &str) -> Option<PathBuf> {
        let path = Path::new(relative);
        let plain = path.components().all(|c| matches!(c, Component::Normal(_)));
        (plain && !relative.is_empty()).then(|| self.library.join(path))
    }

    /// Where a book's file is; the name of nothing when its entry is odd.
    pub fn file(&self, b: &Book, f: &Format) -> PathBuf {
        let name = format!("{}/{}.{}", b.path, f.name, f.kind.to_lowercase());
        self.place(&name).unwrap_or_default()
    }

    pub fn download(&self, req: &Req, me: &Me, id: i64, kind: &str, client: Client) -> Result<Res> {
        me.need(people::DOWNLOAD)?;
        let kind = kind.split('.').next().unwrap_or("").to_lowercase();
        let find = || -> Result<_> {
            let db = self.db()?;
            let book = library::by_id(&db, me, id)?.ok_or(Status(404))?;
            let mut columns = vec![];
            if kind == "kepub" && me.set.embed {
                columns = library::filled(&db, me, library::columns(&db, me)?, &book)?;
                columns.sort_by(|a, b| a.0.label.cmp(&b.0.label));
            }
            Ok((book, columns))
        };
        let (mut book, mut columns) = find()?;
        if kind == "kepub" && book.format("KEPUB").is_none() && book.format("EPUB").is_some() {
            self.make_kepub(id)?;
            (book, columns) = find()?;
        }
        let format = book.format(&kind).ok_or(Status(404))?;
        let path = self.file(&book, format);
        let mut file = File::open(&path).map_err(|e| {
            eprintln!("<4>book {id}: {}: {e}", path.display());
            Status(404)
        })?;
        super::count_download(&*self.db()?, me, id)?;
        if kind == "kepub" && me.set.embed {
            match self.embedded(&path, &book, &columns) {
                Ok(new) => file = new,
                // Better the file as it is than none.
                Err(e) => eprintln!("<4>book {id}: {e:#}"),
            }
        }
        let name = match book.authors.first() {
            Some(a) => format!("{} - {}", book.title, a.name),
            None => book.title.clone(),
        };
        let ending = if kind == "kepub" && client == Client::Kobo { "kepub.epub" } else { &kind };
        let plain = library::ascii(&name);
        let quoted = download_name(plain.trim_end_matches([' ', '-'])).replace(['"', '\\'], "_");
        let named = util::encode(&download_name(&name));
        let offer = format!("attachment; filename=\"{quoted}.{ending}\"; filename*=UTF-8''{named}.{ending}");
        Ok(Res::file(req, file, mime(&kind))?
            .with("Content-Disposition", offer)
            .with("Cache-Control", "no-cache"))
    }

    /// A copy of the book with the library's words about it. The same book
    /// makes the same copy, so a broken download can go on.
    fn embedded(
        &self,
        path: &Path,
        b: &Book,
        columns: &[(Column, Vec<rusqlite::types::Value>)],
    ) -> Result<File> {
        let from = File::open(path)?;
        let changed = from.metadata()?.modified()?;
        let zip = Zip::of(from)?;
        let package = opf::Package::read(&zip)?;
        let new = opf::rewritten(&package.text, b, columns).context("the package has no metadata")?;
        let mut out =
            Writer::new(std::io::BufWriter::with_capacity(256 << 10, http::temporary(&self.cache)?));
        for (i, e) in zip.entries.iter().enumerate() {
            match e.name == package.name {
                true => out.add(&e.name, new.as_bytes(), true)?,
                false => out.copy(&zip, i)?,
            }
        }
        let mut file = out.finish()?.into_inner().map_err(|e| e.into_error())?;
        file.rewind()?;
        file.set_modified(changed.max(UNIX_EPOCH + Duration::from_micros(b.changed.max(0) as u64)))?;
        Ok(file)
    }

    // ------------------------------------------------------------- covers

    /// A book's cover: "og" as it is, or a small copy.
    pub fn cover(&self, req: &Req, me: &Me, which: Which, size: &str) -> Result<Res> {
        let book = {
            let db = self.db()?;
            let (filter, value, archived): (_, &dyn rusqlite::ToSql, _) = match &which {
                Which::Id(id) => ("b.id = :x", id, true),
                Which::Uuid(uuid) => ("b.uuid = :x", uuid, false),
            };
            let what = What { filter, args: &[(":x", value)], archived, ..library::ALL };
            library::list(&db, me, &what, "b.id", 1, 0, false)?.pop()
        };
        if book.is_none() && matches!(which, Which::Uuid(_)) {
            return Err(Status(404).into());
        }
        let path = book
            .filter(|b| b.cover)
            .and_then(|b| Some((b.id, self.place(&format!("{}/cover.jpg", b.path))?)));
        let Some((id, Ok(file))) = path.map(|(id, p)| (id, File::open(p))) else {
            return Ok(Res::new(200, "image/jpeg", NO_COVER).with("Cache-Control", "no-cache"));
        };
        let small = SIZES.iter().find(|s| s.0 == size).map(|s| self.small(id, &file, s.0, s.1));
        let file = match small {
            Some(Ok(small)) => small,
            Some(Err(e)) => {
                eprintln!("<4>cover of book {id}: {e:#}");
                file
            }
            None => file,
        };
        // An address with a version in it always means the same picture.
        let keep = if req.arg("v").is_some() { "private, max-age=31536000, immutable" } else { "no-cache" };
        Ok(Res::file(req, file, "image/jpeg")?.with("Cache-Control", keep))
    }

    /// The small copy of a cover, made when it is first asked for.
    fn small(&self, book: i64, cover: &File, name: &str, width: usize) -> Result<File> {
        let info = cover.metadata()?;
        let changed = info.modified()?;
        let path = self.cache.join(format!("{book}-{name}.jpg"));
        let known = || {
            File::open(&path).ok().filter(|f| f.metadata().is_ok_and(|i| i.modified().ok() == Some(changed)))
        };
        if let Some(file) = known() {
            return Ok(file);
        }
        // One at a time: a large cover needs some megabytes.
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(file) = known() {
            return Ok(file);
        }
        let mut data = vec![];
        cover.take(100 << 20).read_to_end(&mut data)?;
        let small = Picture::read(&data, Some(width))?.scaled(width).jpeg(80)?;
        let new = path.with_extension("new");
        let mut file = File::options().read(true).write(true).create(true).truncate(true).open(&new)?;
        file.write_all(if small.len() < data.len() { &small } else { &data })?;
        file.set_modified(changed)?;
        std::fs::rename(&new, &path)?;
        Ok(file)
    }

    // ------------------------------------------------------------- KEPUBs

    /// Makes the KEPUBs these books lack, one after the other.
    pub fn convert(self: &Arc<Self>, books: Vec<i64>) {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        let idle = !jobs.iter().any(|j| j.end.is_empty());
        for book in books {
            // What failed once would fail again.
            if !jobs.iter().any(|j| j.book == book && j.end != "done") {
                jobs.push(Job { book, title: String::new(), end: String::new() });
            }
        }
        if !idle || !jobs.iter().any(|j| j.end.is_empty()) {
            return;
        }
        let app = self.clone();
        let started = http::thread(move || {
            while let Some(book) = app.jobs(|jobs| jobs.iter().find(|j| j.end.is_empty()).map(|j| j.book)) {
                let end = app.make_kepub(book);
                app.jobs(|jobs| {
                    for j in jobs.iter_mut().filter(|j| j.book == book && j.end.is_empty()) {
                        (j.title, j.end) = match &end {
                            Ok(title) => (title.clone(), "done".into()),
                            Err(e) => (j.title.clone(), format!("{e:#}")),
                        };
                    }
                    let old = jobs.len().saturating_sub(200);
                    jobs.drain(..old);
                });
                if let Err(e) = end {
                    eprintln!("<4>KEPUB of book {book}: {e:#}");
                }
            }
        });
        if let Err(e) = started {
            eprintln!("<4>no KEPUBs for now: {e}");
        }
    }

    pub fn jobs<T>(&self, f: impl FnOnce(&mut Vec<Job>) -> T) -> T {
        f(&mut self.jobs.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Makes a KEPUB of a book's EPUB, puts it into the library and gives the
    /// book's title.
    pub fn make_kepub(&self, id: i64) -> Result<String> {
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let me = Me::nobody(self.settings());
        let book = library::by_id(&*self.db()?, &me, id)?.context("the book is gone")?;
        let epub = book.format("EPUB").context("there is no EPUB")?;
        if book.format("KEPUB").is_some() {
            return Ok(book.title);
        }
        let from = self.file(&book, epub);
        let (new, to) = (from.with_extension("kepub.new"), from.with_extension("kepub"));
        if !to.exists() {
            let made = File::create(&new).map_err(Into::into).and_then(|to| kepub::convert(&from, to));
            if let Err(e) = made.and_then(|_| Ok(std::fs::rename(&new, &to)?)) {
                let _ = std::fs::remove_file(&new);
                return Err(e);
            }
        }
        let size = std::fs::metadata(&to)?.len() as i64;
        let db = self.db()?;
        db.execute(
            "INSERT OR IGNORE INTO data (book, format, uncompressed_size, name) VALUES (?, 'KEPUB', ?, ?)",
            params![id, size, epub.name],
        )?;
        // Readers that have the EPUB get the better file at their next sync.
        db.execute("DELETE FROM kobo_synced_books WHERE book_id = ?", [id])?;
        db.commit()?;
        Ok(book.title)
    }
}

/// The name a download gets: at most 128 bytes, and nothing that means a folder.
fn download_name(text: &str) -> String {
    let mut name = text.replace(['/', ':'], "_").replace('\0', "");
    if name.ends_with('.') {
        name.pop();
        name.push('_');
    }
    let cut = name[..name.floor_char_boundary(128)].trim();
    if cut.is_empty() { "book".into() } else { cut.into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(download_name("A/B: C."), "A_B_ C_");
        assert_eq!(download_name(&"ä".repeat(100)), "ä".repeat(64));
        assert_eq!(
            (download_name(" "), mime("KEPUB"), mime("xyz")),
            ("book".into(), "application/epub+zip", "application/octet-stream")
        );
        assert!(TYPES.is_sorted());
    }
}
