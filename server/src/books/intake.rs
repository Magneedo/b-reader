//! What people send for the library: details, covers and files, checked and put
//! in place. No pages here.

use std::io::Read;
use std::os::unix::fs::FileExt;

use anyhow::{Context, Result, bail};
use rusqlite::types::Value;

use super::edit::{self, Change, Staged};
use super::library::{self, Book, Column, plain};
use super::people::{DELETE, EDIT, UPLOAD};
use super::{Books, Me, extract, pictures};
use crate::client::Call;
use crate::http::{Form, Req, Res, Status, Upload};
use crate::util::{self, Url};

/// The most a picture for a cover may have.
const PICTURE: usize = 24 << 20;

impl Books {
    /// A book with the columns people see.
    pub fn details(&self, me: &Me, id: i64) -> Result<(Book, Vec<(Column, Vec<Value>)>)> {
        let db = self.db()?;
        let b = library::by_id(&db, me, id)?.ok_or(Status(404))?;
        let columns = library::filled(&db, me, library::shown_columns(&db, me)?, &b)?;
        Ok((b, columns))
    }

    /// Writes what a form changed about a book.
    pub fn save(
        &self,
        me: &Me,
        b: &Book,
        columns: &[(Column, Vec<Value>)],
        shown: &[(String, String)],
        form: &Form,
    ) -> Result<()> {
        // Only what is different counts, so that odd values nobody touched can
        // stay.
        let typed = |name: &str| {
            let new = form.has(name).then(|| form.get(name).replace("\r\n", "\n"))?;
            let old = &shown.iter().find(|s| s.0 == name)?.1;
            (new.trim() != old.trim()).then_some(new)
        };
        let all: Vec<Column> = columns.iter().map(|c| c.0.clone()).collect();
        let change = Change::read(&typed, &all).map_err(anyhow::Error::msg)?;
        let cover = self.chosen(me, form)?;
        let mut edit = self.edit()?;
        edit.change(b.id, &change)?;
        if cover.is_some() || (form.has("cover_none") && b.cover) {
            edit.cover(b.id, cover.as_ref())?;
        }
        edit.finish()
    }

    /// The cover somebody picked: a file, or a picture at an address.
    fn chosen(&self, me: &Me, form: &Form) -> Result<Option<Staged>> {
        let mut data = vec![];
        let address = form.get("cover_url").trim();
        if let Some(f) = form.files.iter().find(|f| f.field == "cover" && f.size > 0) {
            (&f.file).take(PICTURE as u64).read_to_end(&mut data)?;
        } else if !address.is_empty() {
            let url = Url::parse(address).context("the cover needs an address like https://…")?;
            let mut call = Call::get(url).wait(20.0);
            call.limit = PICTURE;
            data = call.send().and_then(|r| r.ok()).context("the cover did not come")?.body;
        } else {
            return Ok(None);
        }
        if !me.user.may(UPLOAD) {
            bail!("this account may not add covers");
        }
        let jpeg = pictures::as_jpeg(data).context("the cover cannot be used")?;
        Ok(Some(self.stage(&jpeg[..])?))
    }

    /// {"Merge_books": [1, 2, 3]}: the first gets what only the others have.
    pub fn merge(&self, req: &mut Req, me: &Me) -> Result<Res> {
        me.need(EDIT | DELETE)?;
        let body = req.json()?;
        let ids: Vec<i64> = body["Merge_books"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))
            .collect();
        let [first, others @ ..] = ids.as_slice() else { bail!(Status(400)) };
        let mut edit = self.edit()?;
        for id in &ids {
            library::by_id(&edit.db, me, *id)?.ok_or(Status(404))?;
        }
        edit.merge(*first, others)?;
        edit.finish()?;
        Ok(Res::json(&serde_json::json!({"success": true})))
    }

    /// Makes a book of a file. Gives its number and what to say.
    pub fn add_book(&self, me: &Me, f: &Upload) -> Result<(i64, String)> {
        let (stem, kind) = self.fitting(me, f)?;
        let found = extract::read(&f.file, &kind).unwrap_or_else(|e| {
            eprintln!("<5>an uploaded {kind} says nothing about itself: {e:#}");
            Default::default()
        });
        let mut change = found.change;
        let title = change.title.get_or_insert(edit::line(&stem)).clone();
        change.authors.get_or_insert_with(|| edit::authors(""));
        let cover = found.cover.and_then(|c| pictures::as_jpeg(c).ok()).map(|c| self.stage(&c[..]));
        let (file, cover) = (self.stage(Whole(&f.file, 0))?, cover.transpose()?);
        let mut edit = self.edit()?;
        let sql = "SELECT count(*) FROM books WHERE plain(title) = ?";
        let known: i64 = edit.db.query_row(sql, [plain(&title)], |r| r.get(0))?;
        let id = edit.add(&change)?;
        edit.take(id, &file, &kind)?;
        if let Some(cover) = &cover {
            edit.cover(id, Some(cover))?;
        }
        edit.finish()?;
        let twice = if known > 0 { " There was a book of that name already." } else { "" };
        Ok((id, format!("“{title}” was added.{twice}")))
    }

    /// Adds a file to a book, and the details the book lacks.
    pub fn add_file(&self, me: &Me, id: i64, f: &Upload) -> Result<(i64, String)> {
        let (_, kind) = self.fitting(me, f)?;
        let found = extract::read(&f.file, &kind).unwrap_or_default();
        let file = self.stage(Whole(&f.file, 0))?;
        let cover = found.cover.and_then(|c| pictures::as_jpeg(c).ok());
        let mut edit = self.edit()?;
        let b = library::by_id(&edit.db, me, id)?.context("there is no such book")?;
        let had = b.format("KEPUB").is_some() && kind == "epub";
        edit.take(id, &file, &kind)?;
        let c = found.change;
        let lacks = Change {
            series: c.series.filter(|_| b.series.is_none()),
            index: c.index.filter(|_| b.series.is_none()),
            tags: c.tags.filter(|_| b.tags.is_empty()),
            publisher: c.publisher.filter(|_| b.publishers.is_empty()),
            languages: c.languages.filter(|_| b.languages.is_empty()),
            published: c.published.filter(|_| !b.dated()),
            comment: c.comment.filter(|_| b.comment.as_deref().unwrap_or("").is_empty()),
            ..Change::default()
        };
        edit.change(id, &lacks)?;
        if let Some(cover) = cover.filter(|_| !b.cover) {
            edit.cover(id, Some(&self.stage(&cover[..])?))?;
        }
        edit.finish()?;
        let old = if had { " The KEPUB is still the old one: delete it, and a new one is made." } else { "" };
        Ok((id, format!("The {} was added.{old}", kind.to_uppercase())))
    }

    /// Name without ending, and kind, of a file that may be added.
    fn fitting(&self, me: &Me, f: &Upload) -> Result<(String, String)> {
        let name = f.name.rsplit(['/', '\\']).next().unwrap_or("");
        let (mut stem, kind) = name.rsplit_once('.').context("its name has no ending")?;
        let mut kind = kind.to_lowercase();
        let all = &me.set.formats;
        let allowed = |kind: &str| {
            let any = all.iter().all(|a| a.is_empty());
            (any && !kind.is_empty() && kind.bytes().all(|b| b.is_ascii_alphanumeric()))
                || all.iter().any(|a| a == kind)
        };
        if let Some(short) = stem.strip_suffix(".kepub").filter(|_| kind == "epub" && allowed("kepub")) {
            (stem, kind) = (short, "kepub".into());
        }
        if !allowed(&kind) {
            bail!("files of the kind “{}” may not be added", util::cut(&kind, 20));
        }
        let mut start = [0; 1024];
        let n = f.file.read_at(&mut start, 0)?;
        let start = &start[..n];
        let fits = match kind.as_str() {
            "epub" | "kepub" | "cbz" | "docx" | "odt" => start.starts_with(b"PK"),
            "pdf" => util::position(start, b"%PDF").is_some(),
            _ => !start.is_empty(),
        };
        if !fits {
            bail!("it is no {}", kind.to_uppercase());
        }
        Ok((stem.to_string(), kind))
    }
}

/// A file from its start, wherever others left off reading.
struct Whole<'a>(&'a std::fs::File, u64);

impl Read for Whole<'_> {
    fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.read_at(to, self.1)?;
        self.1 += n as u64;
        Ok(n)
    }
}
