//! Pages to change the library: the details, cover and files of a book, and
//! new books.

use anyhow::{Result, bail};
use rusqlite::types::Value;
use serde_json::json;

use super::edit::{authors, fields, line, parts};
use super::find::{google, open_library, story};
use super::library::{self, Book, Column};
use super::pages::{cover, described, page, size, stars, title};
use super::people::{DELETE, EDIT, UPLOAD};
use super::{Books, Me};
use crate::html::esc;
use crate::http::{Req, Res, Status, Upload};
use crate::web::{self, act, check, field, icon, icon_link, said, select};
use crate::{add, clean, util};

/// The most one upload may have.
const LARGEST: u64 = 2 << 30;
impl Books {
    /// The form for a book's details, and what comes back from it.
    pub fn editor(&self, req: &mut Req, me: &Me, id: i64) -> Result<Res> {
        me.need(EDIT)?;
        let (b, columns) = self.details(me, id)?;
        let mut shown = fields(&b, &columns);
        let mut wrong = String::new();
        if req.is_post() {
            let form = req.form(64 << 20, Some(&self.cache))?;
            match self.save(me, &b, &columns, &shown, &form) {
                Ok(()) => return Ok(said(format!("/library/book/{id}"), "Saved.")),
                Err(e) => wrong = format!("!Not saved: {e:#}."),
            }
            // What was typed stays.
            for (name, value) in &mut shown {
                if form.has(name) {
                    *value = form.get(name).to_string();
                }
            }
            shown.push(("cover_url".into(), form.get("cover_url").into()));
        }
        self.edit_page(me, &b, &columns, &shown, &wrong)
    }

    fn edit_page(
        &self,
        me: &Me,
        b: &Book,
        columns: &[(Column, Vec<Value>)],
        shown: &[(String, String)],
        note: &str,
    ) -> Result<Res> {
        let id = b.id;
        let get = |name: &str| shown.iter().find(|s| s.0 == name).map_or("", |s| s.1.as_str());
        let more = icon_link(&format!("/library/book/{id}/find"), "travel-explore", "Find details");
        let mut out = title("Edit book", &more);
        match note.strip_prefix('!') {
            Some(wrong) => out += &web::wrong(wrong),
            None if note.is_empty() => {}
            None => add!(out, "<p class=\"box\" role=\"status\">{}</p>", esc(note)),
        }
        add!(
            out,
            "<form method=\"post\" action=\"/library/book/{id}/edit\" enctype=\"multipart/form-data\" class=\"book\">\
             <div class=\"front\">"
        );
        let address = get("cover_url");
        out += &match address.starts_with("https://") {
            true => format!("<img src=\"{}\" width=\"360\" height=\"540\" alt=\"New cover\">", esc(address)),
            false => cover(b, "lg", ""),
        };
        if me.user.may(UPLOAD) {
            out += "<label><span>New cover</span><input type=\"file\" name=\"cover\" accept=\"image/jpeg,image/png,image/webp,image/bmp\"></label>";
            out += &field("cover_url", "Or its address", address, " type=\"url\" placeholder=\"https://…\"");
        }
        if b.cover {
            out += &check("cover_none", "No cover", false);
        }
        out += "</div><div><div class=\"fields\">";
        let whole = |html: String| format!("<div class=\"whole\">{html}</div>");
        out += &whole(field("title", "Title", get("title"), " required"));
        out += &whole(field(
            "authors",
            "Authors, with & between them",
            get("authors"),
            " data-names=\"authors\" data-many",
        ));
        out += &field("series", "Series", get("series"), " data-names=\"series\"");
        out += &field("series_index", "Number in the series", get("series_index"), " inputmode=\"decimal\"");
        out += &whole(field(
            "tags",
            "Tags, with commas between them",
            get("tags"),
            " data-names=\"tags\" data-many",
        ));
        out += &field("publisher", "Publisher", get("publisher"), " data-names=\"publishers\"");
        out += &field("pubdate", "Published", get("pubdate"), " type=\"date\"");
        out += &field("languages", "Languages", get("languages"), " data-names=\"languages\" data-many");
        out += &select("rating", "Rating", get("rating"), &rating());
        let comments = get("comments");
        out += &whole(text("comments", "Description", comments, true));
        for (c, _) in columns {
            let name = format!("custom_column_{}", c.id);
            let now = get(&name);
            let html = match c.kind.as_str() {
                "comments" => whole(text(&name, &c.name, now, true)),
                "rating" => select(&name, &c.name, now, &rating()),
                "bool" => {
                    let all =
                        [("", "–"), ("1", "Yes"), ("0", "No")].map(|(v, w)| (v.to_string(), w.to_string()));
                    select(&name, &c.name, now, &all)
                }
                "enumeration" => {
                    let mut all: Vec<&str> = c.choices();
                    all.insert(0, "");
                    if !all.contains(&now) {
                        all.push(now);
                    }
                    let all: Vec<_> = all.iter().map(|v| (v.to_string(), v.to_string())).collect();
                    select(&name, &c.name, now, &all)
                }
                "datetime" => field(&name, &c.name, now, " type=\"date\""),
                "int" | "float" => field(&name, &c.name, now, " inputmode=\"decimal\""),
                _ => {
                    let many = if c.multiple { " data-many" } else { "" };
                    field(&name, &c.name, now, &format!(" data-names=\"{name}\"{many}"))
                }
            };
            out += &html;
        }
        out += &whole(text(
            "identifiers",
            "Numbers, one on each line, like isbn: 9780141439600",
            get("identifiers"),
            false,
        ));
        out += &field("sort", "Title for sorting", get("sort"), "");
        out += &field("author_sort", "Authors for sorting", get("author_sort"), "");
        add!(
            out,
            "</div><p class=\"row\"><button class=\"main\">Save</button>\
             <a class=\"button\" href=\"/library/book/{id}\">Cancel</a></p></div></form>"
        );

        // The files.
        let may = |role: i64| me.user.may(role);
        out += "<section class=\"box\"><h2>Files</h2>";
        if !b.formats.is_empty() {
            out += "<ul class=\"rows\">";
        }
        for f in &b.formats {
            let (kind, small) = (esc(&f.kind), util::encode(&f.kind.to_lowercase()));
            add!(
                out,
                "<li><a href=\"/download/{id}/{small}\" download>{kind} <small>{}</small></a>",
                size(f.size)
            );
            if may(DELETE) {
                let (to, words) =
                    (format!("/library/book/{id}/delete/{small}"), format!("Delete the {}", f.kind));
                out += &act(&to, "icon", "delete", &words, &format!("{words}?"));
            }
            out += "</li>";
        }
        if !b.formats.is_empty() {
            out += "</ul>";
        }
        if b.format("EPUB").is_some() && b.format("KEPUB").is_none() {
            out += &act(&format!("/library/book/{id}/convert"), "", "", "Make a KEPUB for Kobos", "");
        }
        if may(UPLOAD) && me.set.uploading {
            add!(
                out,
                "<form method=\"post\" action=\"/library/add\" enctype=\"multipart/form-data\" data-upload>\
                 <input type=\"hidden\" name=\"book_id\" value=\"{id}\">\
                 <label><span>Add a file, or a newer one</span>\
                 <input type=\"file\" name=\"btn-upload-format\" required accept=\"{}\"></label>\
                 <button>Add</button><progress max=\"1\" hidden></progress></form>",
                endings(me)
            );
        }
        out += "</section>";
        Ok(page(me, &format!("Edit {}", b.title), &format!("<div class=\"page wide\">{out}</div>")))
    }

    /// Makes the KEPUB of a book at once.
    pub fn convert_one(&self, me: &Me, id: i64) -> Result<Res> {
        me.need(EDIT)?;
        library::by_id(&*self.db()?, me, id)?.ok_or(Status(404))?;
        let to = format!("/library/book/{id}/edit");
        Ok(match self.make_kepub(id) {
            Ok(_) => said(to, "The KEPUB is ready."),
            Err(e) => said(to, &format!("No KEPUB: {e:#}.")),
        })
    }

    /// Deletes a book, or one of its files.
    pub fn delete(&self, me: &Me, id: i64, kind: Option<&str>) -> Result<Res> {
        me.need(DELETE)?;
        let mut edit = self.edit()?;
        let b = library::by_id(&edit.db, me, id)?.ok_or(Status(404))?;
        match kind {
            Some(kind) => edit.drop_file(id, kind)?,
            None => edit.delete(id)?,
        }
        edit.finish()?;
        Ok(match kind {
            Some(kind) => {
                said(format!("/library/book/{id}/edit"), &format!("The {} is gone.", kind.to_uppercase()))
            }
            None => said("/library", &format!("“{}” is gone.", b.title)),
        })
    }

    // --------------------------------------------------------------- uploads

    /// New books, or a file for a known one.
    pub fn upload(&self, req: &mut Req, me: &Me) -> Result<Res> {
        me.need(UPLOAD)?;
        if !me.set.uploading {
            bail!(Status(403));
        }
        if !req.is_post() {
            let all = me.set.formats.join(", ");
            let body = format!(
                "<div class=\"page\">{}<form method=\"post\" enctype=\"multipart/form-data\" class=\"drop\" data-upload>\
                 <label><span>Files, or drop them here</span><input type=\"file\" name=\"btn-upload\" multiple required accept=\"{}\"></label>\
                 <p class=\"dim\">Title, authors and cover come from the files. Possible are {}.</p><progress max=\"1\" hidden></progress>\
                 <button class=\"main\">Add</button></form></div>",
                title("Add files", ""),
                endings(me),
                esc(&all)
            );
            return Ok(page(me, "Add files", &body));
        }
        let form = req.form(LARGEST, Some(&self.cache))?;
        let files: Vec<&Upload> = form.files.iter().filter(|f| !f.name.is_empty()).collect();
        let (mut done, mut wrong) = (vec![], vec![]);
        for f in &files {
            let result = match f.field.as_str() {
                "btn-upload-format" => self.add_file(me, form.get("book_id").parse().unwrap_or(0), f),
                _ => self.add_book(me, f),
            };
            match result {
                Ok(book) => done.push(book),
                Err(e) => wrong.push(format!("“{}” was not added: {e:#}.", f.name)),
            }
        }
        if files.is_empty() {
            wrong.push("Choose a file first.".into());
        }
        let edits = me.user.may(super::people::EDIT);
        let to = match done.as_slice() {
            [(id, _)] if edits => format!("/library/book/{id}/edit"),
            [(id, _)] => format!("/library/book/{id}"),
            [] => "/library/add".into(),
            _ => "/library?sort=new".into(),
        };
        let mut words = match done.as_slice() {
            [] => String::new(),
            [(_, words)] => words.clone(),
            all => format!("{} books were added.", all.len()),
        };
        if !wrong.is_empty() {
            words = format!("{words} {}", util::cut(&wrong.join(" "), 280)).trim().to_string();
        }
        // The script that shows how far it is goes there by itself.
        let script = req.header("x-requested-with") == Some("XMLHttpRequest");
        let res = said(to.clone(), &words);
        Ok(if script { res.go(&json!({"location": to})) } else { res })
    }
}

impl Books {
    /// Looks for a book's details, and puts what was picked into the form.
    pub fn find(&self, req: &mut Req, me: &Me, id: i64) -> Result<Res> {
        me.need(EDIT)?;
        let (b, columns) = self.details(me, id)?;
        if req.is_post() {
            let form = req.form(1 << 20, None)?;
            let mut shown = fields(&b, &columns);
            shown.push(("cover_url".into(), String::new()));
            for (name, value) in &mut shown {
                let new = form.get(name).trim();
                *value = match name.as_str() {
                    _ if new.is_empty() => continue,
                    // These add up.
                    "tags" => parts(&format!("{value},{new}"), ',').join(", "),
                    "identifiers" => format!("{value}\n{new}").trim().into(),
                    _ => new.into(),
                };
            }
            if form.has("work") {
                match story(form.get("work")) {
                    Ok(t) if !t.is_empty() => {
                        shown.iter_mut().filter(|s| s.0 == "comments").for_each(|s| s.1 = t.clone());
                    }
                    Ok(_) => {}
                    Err(e) => eprintln!("<5>no description from Open Library: {e:#}"),
                }
            }
            return self.edit_page(
                me,
                &b,
                &columns,
                &shown,
                "Nothing is saved yet: look it over, then save.",
            );
        }
        let first = b.ordered().first().map_or(String::new(), |a| library::shown(&a.name));
        let usual = format!("{} {}", b.title, if first == "Unknown" { "" } else { &first });
        let words = line(&req.arg("query").unwrap_or(usual));
        let (one, two) = std::thread::scope(|s| {
            let other = s.spawn(|| open_library(&words));
            (google(&words, &me.set.google_key), other.join().unwrap_or_else(|_| bail!("stopped")))
        });
        let mut out = format!(
            "{}<form class=\"row\" role=\"search\"><label class=\"search grow\"><span class=\"off\">Title, author or ISBN</span>{}\
             <input type=\"search\" name=\"query\" value=\"{}\"></label><button class=\"main\">Search</button></form>",
            title(
                "Find details",
                &icon_link(&format!("/library/book/{id}/edit"), "close", "Back to the book")
            ),
            icon("search"),
            esc(&words)
        );
        let mut hits = vec![];
        for (place, result) in [("Google Books", one), ("Open Library", two)] {
            match result {
                Ok(found) => hits.push(found),
                Err(e) => {
                    eprintln!("<5>{place}: {e:#}");
                    out += &web::wrong(&format!("{place} did not answer."));
                }
            }
        }
        if hits.iter().all(|h| h.is_empty()) {
            out += &web::empty("search", "Nothing was found. Fewer words may help.");
        }
        out += "<ul class=\"rows hits\">";
        // The best of both first.
        let most = hits.iter().map(|h| h.len()).max().unwrap_or(0);
        for hit in (0..most).flat_map(|n| hits.iter().filter_map(move |h| h.get(n))) {
            out += "<li>";
            if hit.cover.starts_with("https://") {
                add!(out, "<img src=\"{}\" alt=\"\" loading=\"lazy\">", esc(&hit.cover));
            } else {
                out += "<span class=\"blank\"></span>";
            }
            let by = authors(hit.get("authors")).join(", ").replace('|', ",");
            let from = [hit.get("publisher"), hit.get("pubdate").get(..4).unwrap_or(""), hit.place];
            let from: Vec<&str> = from.into_iter().filter(|f| !f.is_empty()).collect();
            add!(
                out,
                "<div class=\"grow\"><b>{}</b><div>{}</div><small>{}</small><p>{}</p></div>",
                esc(hit.get("title")),
                esc(&by),
                esc(&from.join(" · ")),
                esc(&util::cut(&clean::words(hit.get("comments")), 240))
            );
            add!(out, "<form method=\"post\" action=\"/library/book/{id}/find\">");
            for (name, value) in hit.fields.iter().filter(|f| !f.1.is_empty()) {
                add!(out, "<input type=\"hidden\" name=\"{name}\" value=\"{}\">", esc(value));
            }
            out += "<button>Use this</button></form></li>";
        }
        out += "</ul>";
        Ok(page(me, "Find details", &format!("<div class=\"page wide\">{out}</div>")))
    }
}

/// What a file chooser offers.
fn endings(me: &Me) -> String {
    let all: Vec<String> =
        me.set.formats.iter().filter(|f| !f.is_empty()).map(|f| format!(".{}", esc(f))).collect();
    all.join(",")
}

/// A field for longer text; `rich` when it may have bold words, lists and links.
fn text(name: &str, words: &str, value: &str, rich: bool) -> String {
    let look = match rich {
        true => format!("<div class=\"text rich\" hidden>{}</div>", described(value)),
        false => String::new(),
    };
    let rows = if rich { 9 } else { 3 };
    format!(
        "<label><span>{}</span><textarea name=\"{name}\" rows=\"{rows}\">\n{}</textarea></label>{look}",
        esc(words),
        esc(value)
    )
}

fn rating() -> Vec<(String, String)> {
    let words = |n: i64| match n {
        0 => "None".to_string(),
        n => util::between(&stars(n), ">", "<").unwrap_or("").to_string(),
    };
    (0..=10).map(|n| (n.to_string(), words(n))).collect()
}
