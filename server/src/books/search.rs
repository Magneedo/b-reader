//! What an address of the library asks for, the form to search by fields, and
//! names to choose from.

use anyhow::{Result, bail};
use rusqlite::types::Value;
use serde_json::json;

use super::library::{self, Column, GROUPS, Group, plain};
use super::pages::{Look, page, title};
use super::{Books, Me, languages, shelves};
use crate::add;
use crate::http::{Req, Res, Status};
use crate::web::{field, select};

/// What the form asks for, as a condition with its values.
pub struct Asked {
    pub filter: String,
    pub args: Vec<(String, Value)>,
    /// Those the reader archived count too.
    pub archived: bool,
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

    pub fn read(look: &Look, me: &Me, columns: &[Column]) -> Result<Asked> {
        let mut asked = Asked { filter: "1".into(), args: vec![], archived: false };
        let get = |name: &str| Some(look.get(name)).filter(|v| !v.is_empty()).map(str::to_string);
        if let Some(q) = get("q") {
            asked.archived = true;
            match library::words(&q) {
                Some(words) => {
                    asked.filter = library::found(columns);
                    asked.args.push((":words".into(), Value::Text(words)));
                }
                None => asked.filter = "0".into(),
            }
        }
        if let Some(id) = get("shelf") {
            asked.put("h.shelf = :v", Value::Integer(super::number(&id)?));
        }
        for g in &GROUPS {
            if let Some(id) = get(&format!("by_{}", g.key)) {
                match id.as_str() {
                    "-1" => asked.filter += &format!(" AND {}", g.books("-1")),
                    _ => asked.put(&g.books(&id).replace(":x", ":v"), Value::Text(id)),
                }
            }
        }
        let guest = me.user.guest() || me.account.is_none();
        let more = match look.get("show") {
            "" => String::new(),
            _ if guest => bail!(Status(403)),
            "finished" => library::finished(me),
            "reading" => format!("{} AND NOT {}", library::has("place"), library::finished(me)),
            "unread" => format!("NOT {} AND NOT {}", library::has("place"), library::finished(me)),
            "favorites" => library::has("favorite"),
            "downloaded" => "b.id IN (SELECT book_id FROM downloads WHERE user_id = :me)".into(),
            "archived" => {
                asked.archived = true;
                "b.id IN (SELECT book_id FROM archived_book WHERE user_id = :me AND is_archived = 1)".into()
            }
            _ => bail!(Status(404)),
        };
        if !more.is_empty() {
            asked.filter += &format!(" AND {more}");
        }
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
        Ok(asked)
    }
}

/// The names of all fields one can search by, with their words.
pub fn words(me: &Me, columns: &[Column]) -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = [
        ("title", "Title"),
        ("authors", "Author"),
        ("publisher", "Publisher"),
        ("comments", "Description"),
        ("publishstart", "Published from"),
        ("publishend", "Published until"),
        ("rating_from", "Rated at least"),
        ("rating_to", "Rated at most"),
    ]
    .map(|(n, w)| (n.to_string(), w.to_string()))
    .to_vec();
    for (name, words) in LISTS {
        all.push((name.into(), words.into()));
        all.push((format!("without_{name}"), format!("Without {}", words.to_lowercase())));
    }
    if !me.user.guest() {
        all.push(("read_status".into(), "Finished".into()));
    }
    for c in columns {
        match c.kind.as_str() {
            "datetime" | "int" | "float" => {
                all.push((format!("column_{}_from", c.id), format!("{}, from", c.name)));
                all.push((format!("column_{}_to", c.id), format!("{}, to", c.name)));
            }
            _ => all.push((format!("column_{}", c.id), c.name.clone())),
        }
    }
    all
}

impl Books {
    /// The form; what was asked before is still in it.
    pub fn fields(&self, req: &Req, me: &Me) -> Result<Res> {
        let look = Look::of(req);
        let columns = library::shown_columns(&*self.db()?, me)?;
        let mut out = title("Search by fields", "") + "<form action=\"/library\"><div class=\"fields\">";
        let mut plain = look.clone();
        let stars: Vec<(String, String)> =
            (1..=5).map(|n| (n.to_string(), format!("{n} star{}", if n == 1 { "" } else { "s" }))).collect();
        let pairs = |all: &[(&str, &str)]| all.iter().map(|(v, w)| (v.to_string(), w.to_string())).collect();
        for (name, words) in self::words(me, &columns) {
            plain.0.retain(|a| a.0 != name);
            let column = name.strip_prefix("column_").and_then(|n| n.split('_').next());
            let column = columns.iter().find(|c| Some(c.id.to_string().as_str()) == column);
            let list = name.strip_prefix("without_").unwrap_or(&name);
            let mut choices: Vec<(String, String)> = match (column.map(|c| c.kind.as_str()), &*name) {
                (Some("rating"), _) | (_, "rating_from" | "rating_to") => stars.clone(),
                (Some("bool"), _) => pairs(&[("1", "Yes"), ("0", "No"), ("none", "Not set")]),
                (_, "read_status") => pairs(&[("True", "Yes"), ("False", "No")]),
                (Some("enumeration"), _) => column
                    .map_or(vec![], |c| pairs(&c.choices().into_iter().map(|v| (v, v)).collect::<Vec<_>>())),
                _ => vec![],
            };
            if !choices.is_empty() {
                choices.insert(0, (String::new(), "Any".into()));
                out += &select(&name, &words, look.get(&name), &choices);
                continue;
            }
            let more = match (column.map(|c| c.kind.as_str()), list) {
                (Some("datetime"), _) | (_, "publishstart" | "publishend") => " type=\"date\"".into(),
                (Some("int" | "float"), _) => " inputmode=\"decimal\"".into(),
                (_, "authors") => " data-names=\"authors\"".into(),
                (_, "publisher") => " data-names=\"publishers\"".into(),
                (_, l) if LISTS.iter().any(|x| x.0 == l) => format!(" data-names=\"{l}\" data-many"),
                _ => String::new(),
            };
            out += &field(&name, &words, look.get(&name), &more);
        }
        add!(
            out,
            "</div>{}<p class=\"dim\">Separate several names with commas.</p><p class=\"row\">\
             <button class=\"main\">Search</button><a class=\"button\" href=\"/library/fields\">Clear</a></p></form>",
            plain.hidden(&[])
        );
        Ok(page(me, "Search by fields", &format!("<div class=\"page\">{out}</div>")))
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
