//! Search by fields: the form, what it asks for, and names to choose from.

use anyhow::{Result, bail};
use rusqlite::types::Value;
use serde_json::json;

use super::library::{self, Column, Group, plain};
use super::{Books, Db, Me, languages, shelves};
use crate::add;
use crate::html::esc;
use crate::http::{Req, Res, Status};
use crate::util;

/// What the form asks for, as a condition with its values.
pub struct Asked {
    pub filter: String,
    pub args: Vec<(String, Value)>,
}

/// Fields that take several names: field, words.
const LISTS: [(&str, &str); 5] = [
    ("tags", "Tags"),
    ("series", "Series"),
    ("shelves", "Shelves"),
    ("languages", "Languages"),
    ("formats", "File types"),
];

impl Asked {
    fn put(&mut self, condition: &str, value: Value) {
        let name = format!(":p{}", self.args.len());
        self.filter += " AND ";
        self.filter += &condition.replace(":v", &name);
        self.args.push((name, value));
    }

    /// What a request to the simple search or the form asks for.
    pub fn by(db: &Db, req: &Req, me: &Me, kind: &str) -> Result<Asked> {
        let columns = library::shown_columns(db, me)?;
        if kind != "search" {
            return Ok(Asked::read(req, me, &columns))
                .and_then(|a| if a.is_empty() { bail!(Status(400)) } else { Ok(a) });
        }
        Ok(match library::words(&req.arg("query").unwrap_or_default()) {
            Some(words) => {
                Asked { filter: library::found(&columns), args: vec![(":words".into(), Value::Text(words))] }
            }
            None => Asked { filter: "0".into(), args: vec![] },
        })
    }

    pub fn is_empty(&self) -> bool {
        self.filter == "1"
    }

    pub fn read(req: &Req, me: &Me, columns: &[Column]) -> Asked {
        let mut asked = Asked { filter: "1".into(), args: vec![] };
        let all = req.args();
        let get = |name: &str| {
            all.iter().find(|a| a.0 == name).map(|a| a.1.trim()).filter(|v| !v.is_empty()).map(str::to_string)
        };
        let text = |t: String| Value::Text(plain(&t));
        let any = |names: &str, link: &str, to: &str| {
            format!(
                "EXISTS (SELECT 1 FROM {link} l JOIN {names} x ON x.id = l.{to}
                 WHERE l.book = b.id AND instr(plain(x.name), :v))"
            )
        };
        if let Some(t) = get("title") {
            asked.put("instr(plain(b.title), :v)", text(t));
        }
        if let Some(t) = get("authors") {
            asked.put(&any("authors", "books_authors_link", "author"), text(t.replace(',', "|")));
        }
        if let Some(t) = get("publisher") {
            asked.put(&any("publishers", "books_publishers_link", "publisher"), text(t));
        }
        if let Some(t) = get("comments") {
            asked.put("instr(plain((SELECT text FROM comments WHERE book = b.id)), :v)", text(t));
        }
        for (name, sign) in [("publishstart", ">="), ("publishend", "<=")] {
            if let Some(day) = get(name) {
                asked.put(&format!("substr(b.pubdate, 1, 10) {sign} :v"), Value::Text(day));
                asked.filter += " AND b.pubdate > '0132'";
            }
        }
        for (name, sign) in [("rating_from", ">="), ("rating_to", "<=")] {
            if let Some(n) = get(name).and_then(|n| n.parse::<f64>().ok()) {
                let rating = "(SELECT r.rating FROM books_ratings_link l JOIN ratings r ON r.id = l.rating WHERE l.book = b.id)";
                asked.put(&format!("{rating} {sign} :v"), Value::Real(n * 2.0));
            }
        }
        match get("read_status").as_deref() {
            Some("True") => asked.filter += &format!(" AND {}", library::finished(me)),
            Some("False") => asked.filter += &format!(" AND NOT {}", library::finished(me)),
            _ => {}
        }
        for (field, _) in LISTS {
            for (name, not) in [(field.to_string(), ""), (format!("without_{field}"), "NOT ")] {
                let Some(names) = get(&name) else { continue };
                let names: Vec<String> = names
                    .split(',')
                    .map(plain)
                    .map(|n| n.trim().to_string())
                    .filter(|n| !n.is_empty())
                    .collect();
                let one = |tables: &str| format!("{not}EXISTS (SELECT 1 FROM {tables} WHERE ");
                match field {
                    // A book has one series but may be on any of these shelves.
                    "series" | "shelves" => {
                        let is = "IN (SELECT value FROM json_each(:v)))";
                        let sql = match field {
                            "series" => format!(
                                "{}l.book = b.id AND plain(x.name) {is}",
                                one("books_series_link l JOIN series x ON x.id = l.series")
                            ),
                            _ => format!(
                                "{}l.book_id = b.id AND (x.is_public = 1 OR x.user_id = :me) AND plain(x.name) {is}",
                                one("book_shelf_link l JOIN shelf x ON x.id = l.shelf")
                            ),
                        };
                        asked.put(&sql, Value::Text(json!(names).to_string()));
                    }
                    "tags" => {
                        let from = one("books_tags_link l JOIN tags x ON x.id = l.tag");
                        for n in names {
                            asked
                                .put(&format!("{from}l.book = b.id AND plain(x.name) = :v)"), Value::Text(n));
                        }
                    }
                    "languages" => {
                        let from = one("books_languages_link l JOIN languages x ON x.id = l.lang_code");
                        for n in names {
                            let code = languages::code(&n).unwrap_or("?");
                            asked.put(
                                &format!("{from}l.book = b.id AND x.lang_code = :v)"),
                                Value::Text(code.into()),
                            );
                        }
                    }
                    _ => {
                        for n in names {
                            asked.put(
                                &format!("{}x.book = b.id AND lower(x.format) = :v)", one("data x")),
                                Value::Text(n),
                            );
                        }
                    }
                }
            }
        }
        for c in columns {
            let (name, from) = (format!("column_{}", c.id), c.source());
            let has = |what: &str| format!("EXISTS (SELECT 1 FROM {from} c WHERE c.book = b.id AND {what})");
            match c.kind.as_str() {
                "datetime" | "int" | "float" => {
                    for (end, sign) in [("from", ">="), ("to", "<=")] {
                        let Some(v) = get(&format!("{name}_{end}")) else { continue };
                        match c.kind.as_str() {
                            "datetime" => {
                                asked.put(&has(&format!("substr(c.value, 1, 10) {sign} :v")), Value::Text(v))
                            }
                            _ => {
                                if let Ok(n) = v.parse() {
                                    asked.put(&has(&format!("c.value {sign} :v")), Value::Real(n));
                                }
                            }
                        }
                    }
                }
                "bool" => match get(&name).as_deref() {
                    Some("none") => asked.filter += &format!(" AND NOT {}", has("c.value NOT NULL")),
                    Some(v @ ("0" | "1")) => {
                        asked.filter += &format!(" AND {}", has(&format!("(c.value <> 0) = {v}")));
                    }
                    _ => {}
                },
                "rating" => {
                    if let Some(n) = get(&name).and_then(|n| n.parse::<f64>().ok()) {
                        asked.put(&has("c.value = :v"), Value::Real(n * 2.0));
                    }
                }
                _ => {
                    if let Some(t) = get(&name) {
                        asked.put(&has("instr(plain(c.value), :v)"), text(t));
                    }
                }
            }
        }
        asked
    }
}

impl Books {
    /// The form; what was asked before is still in it.
    pub fn advanced(&self, db: &Db, req: &Req, me: &Me, columns: &[Column]) -> Result<Res> {
        let all = req.args();
        let get = |name: &str| all.iter().find(|a| a.0 == name).map_or("", |a| a.1.trim());
        let field = |name: &str, words: &str, more: &str| {
            format!(
                "<label><span>{}</span><input name=\"{name}\" value=\"{}\"{more}></label>",
                esc(words),
                esc(get(name))
            )
        };
        let choice = |name: &str, words: &str, options: &[(&str, &str)]| {
            let mut out = format!(
                "<label><span>{}</span><select name=\"{name}\"><option value=\"\">Any</option>",
                esc(words)
            );
            for (value, words) in options {
                let on = if get(name) == *value { " selected" } else { "" };
                add!(out, "<option value=\"{}\"{on}>{}</option>", esc(value), esc(words));
            }
            out + "</select></label>"
        };
        let day = " type=\"date\"";
        let mut out = String::from(
            "<h1>Search by fields</h1><form class=\"card\" action=\"/advsearch/stored\"><div class=\"fields\">",
        );
        out += &field("title", "Title", "");
        out += &field("authors", "Author", " data-names=\"authors\"");
        out += &field("publisher", "Publisher", " data-names=\"publishers\"");
        out += &field("comments", "Description", "");
        for (name, words) in LISTS {
            let more = format!(" data-names=\"{name}\" data-many");
            out += &field(name, words, &more);
            out += &field(&format!("without_{name}"), &format!("Without {}", words.to_lowercase()), &more);
        }
        out += &field("publishstart", "Published from", day);
        out += &field("publishend", "Published until", day);
        let stars: Vec<(String, String)> =
            (1..=5).map(|n| (n.to_string(), format!("{n} star{}", if n == 1 { "" } else { "s" }))).collect();
        let stars: Vec<(&str, &str)> = stars.iter().map(|s| (s.0.as_str(), s.1.as_str())).collect();
        out += &choice("rating_from", "Rated at least", &stars);
        out += &choice("rating_to", "Rated at most", &stars);
        if !me.user.guest() {
            out += &choice("read_status", "Read", &[("True", "Yes"), ("False", "No")]);
        }
        for c in columns {
            let (id, name) = (format!("column_{}", c.id), &c.name);
            match c.kind.as_str() {
                "datetime" | "int" | "float" => {
                    let more = if c.kind == "datetime" { day } else { " type=\"number\" step=\"any\"" };
                    out += &field(&format!("{id}_from"), &format!("{name}, from"), more);
                    out += &field(&format!("{id}_to"), &format!("{name}, to"), more);
                }
                "bool" => out += &choice(&id, name, &[("1", "Yes"), ("0", "No"), ("none", "Not set")]),
                "rating" => out += &choice(&id, name, &stars),
                "enumeration" => {
                    let all: Vec<(&str, &str)> = c.choices().into_iter().map(|v| (v, v)).collect();
                    out += &choice(&id, name, &all);
                }
                _ => out += &field(&id, name, ""),
            }
        }
        out += "</div><p class=\"row\"><button class=\"main\">Search</button>\
                <a class=\"button plain\" href=\"/advsearch\">Clear</a></p>\
                <p class=\"muted\">Separate several names with commas.</p></form>";
        self.page(db, req, me, "Search by fields", "advsearch", &out)
    }

    /// Names that contain what somebody types: [{"name": "Jane Austen"}, …]
    pub fn suggest(&self, req: &Req, me: &Me, kind: &str) -> Result<Res> {
        let term = plain(req.arg("q").unwrap_or_default().trim());
        let db = self.db()?;
        let key = match kind {
            "authors" => "author",
            "tags" => "category",
            "publishers" => "publisher",
            "languages" => "language",
            other => other,
        };
        let mut names: Vec<String> = match key {
            // One of the owner's columns.
            _ if key.starts_with("custom_column_") => {
                let all = library::shown_columns(&db, me)?;
                let c = all.iter().find(|c| c.linked && key[14..] == c.id.to_string()).ok_or(Status(404))?;
                let sql = format!("SELECT DISTINCT CAST(value AS TEXT) FROM custom_column_{}", c.id);
                library::rows(&db, &sql, me, &[], |r| r.get(0))?
            }
            "shelves" => shelves::all(&db, me)?.into_iter().map(|s| s.name).collect(),
            // While editing a language may be new to the library.
            "language" if me.user.may(super::people::EDIT) => {
                languages::all().map(|l| l.2.to_string()).collect()
            }
            key => Group::of(key)
                .ok_or(Status(404))?
                .members(&db, me, true)?
                .into_iter()
                .map(|m| m.name)
                .collect(),
        };
        names.retain(|n| plain(n).contains(&term));
        // Names that begin like that first.
        names.sort_by_key(|n| !plain(n).starts_with(&term));
        names.truncate(20);
        Ok(Res::json(&names.iter().map(|n| json!({"name": n})).collect()))
    }
}

/// The query of a search without its own way back.
pub fn without(query: &str, name: &str) -> String {
    let rest = util::pairs(query).into_iter().filter(|p| p.0 != name);
    let all: Vec<String> = rest.map(|p| format!("{}={}", util::encode(&p.0), util::encode(&p.1))).collect();
    all.join("&")
}
