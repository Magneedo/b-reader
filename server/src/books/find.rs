//! Details about a book from Google Books and Open Library.

use anyhow::{Result, bail};
use serde_json::Value;

use super::edit::line;
use super::{languages, library};
use crate::client::Call;
use crate::util::{self, Url};

/// One book somewhere else: fields of the form for details, and what is only
/// for the list.
pub struct Hit {
    pub place: &'static str,
    pub fields: Vec<(&'static str, String)>,
    /// A small picture.
    pub cover: String,
}

impl Hit {
    pub fn get(&self, name: &str) -> &str {
        self.fields.iter().find(|f| f.0 == name).map_or("", |f| &f.1)
    }
}

/// Where the two are, or a stand-in for tests.
fn ask(env: &str, home: &str, path: &str, query: &[(&str, &str)]) -> Result<Value> {
    let home = std::env::var(env).unwrap_or(home.into());
    let url = Url::parse(&format!("{home}{path}?{}", util::query(query.iter().copied())))?;
    Call::get(url).wait(10.0).send()?.ok()?.json()
}

fn text(v: &Value) -> String {
    line(v.as_str().unwrap_or(""))
}

fn list(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().map(text).filter(|t| !t.is_empty()).collect()
}

/// Codes as names, for the form.
fn spoken(codes: &[String]) -> String {
    let all: Vec<&str> = codes.iter().filter_map(|c| languages::code(c)).map(languages::name).collect();
    all.join(", ")
}

pub fn google(words: &str, key: &str) -> Result<Vec<Hit>> {
    let mut query = vec![("q", words), ("maxResults", "10")];
    if !key.is_empty() {
        query.push(("key", key));
    }
    let found = ask("GOOGLE_BOOKS", "https://www.googleapis.com", "/books/v1/volumes", &query)?;
    let hit = |item: &Value| {
        let v = &item["volumeInfo"];
        let small =
            text(&v["imageLinks"]["thumbnail"]).replace("http://", "https://").replace("&edge=curl", "");
        let mut numbers = format!("google: {}", text(&item["id"]));
        for n in v["industryIdentifiers"].as_array().into_iter().flatten().filter(|n| n["type"] == "ISBN_13")
        {
            numbers = format!("isbn: {}\n{numbers}", text(&n["identifier"]));
        }
        Hit {
            place: "Google Books",
            fields: vec![
                ("title", text(&v["title"])),
                ("authors", list(&v["authors"]).join(" & ")),
                ("publisher", text(&v["publisher"])),
                ("pubdate", day(&text(&v["publishedDate"]))),
                ("languages", spoken(&[text(&v["language"])])),
                ("tags", list(&v["categories"]).join(", ")),
                ("comments", v["description"].as_str().unwrap_or("").trim().into()),
                ("rating", v["averageRating"].as_f64().map_or(String::new(), |r| format!("{:.0}", r * 2.0))),
                ("identifiers", numbers),
                (
                    "cover_url",
                    if small.is_empty() { String::new() } else { format!("{small}&fife=w800-h900") },
                ),
            ],
            cover: small,
        }
    };
    Ok(found["items"].as_array().into_iter().flatten().map(hit).collect())
}

pub fn open_library(words: &str) -> Result<Vec<Hit>> {
    let own = "key,title,author_name,first_publish_year,subject,cover_i,editions,editions.key,editions.title,\
               editions.isbn,editions.language,editions.publisher,editions.publish_date,editions.cover_i";
    let query = [("q", words), ("limit", "10"), ("fields", own)];
    let found = ask("OPEN_LIBRARY", "https://openlibrary.org", "/search.json", &query)?;
    let hit = |work: &Value| {
        // The edition that fits the search best.
        let e = &work["editions"]["docs"][0];
        let number = |v: &Value| v.as_i64().filter(|n| *n > 0);
        let cover = number(&e["cover_i"]).or(number(&work["cover_i"]));
        let at = |size: &str| {
            cover.map_or(String::new(), |n| format!("https://covers.openlibrary.org/b/id/{n}-{size}.jpg"))
        };
        let id = text(&e["key"]).trim_start_matches("/books/").to_string();
        let mut numbers = if id.is_empty() { String::new() } else { format!("openlibrary: {id}") };
        if let Some(isbn) = list(&e["isbn"]).into_iter().find(|n| n.len() == 13) {
            numbers = format!("isbn: {isbn}\n{numbers}");
        }
        let year = work["first_publish_year"].as_i64().map_or(String::new(), |y| format!("{y:04}"));
        let title = Some(text(&e["title"])).filter(|t| !t.is_empty()).unwrap_or(text(&work["title"]));
        Hit {
            place: "Open Library",
            fields: vec![
                ("title", title),
                ("authors", list(&work["author_name"]).join(" & ")),
                ("publisher", list(&e["publisher"]).into_iter().next().unwrap_or_default()),
                ("pubdate", day(&year)),
                ("languages", spoken(&list(&e["language"]))),
                (
                    "tags",
                    list(&work["subject"])
                        .into_iter()
                        .filter(|s| s.len() < 40)
                        .take(5)
                        .collect::<Vec<_>>()
                        .join(", "),
                ),
                ("identifiers", numbers),
                ("cover_url", at("L")),
                ("work", text(&work["key"])),
            ],
            cover: at("M"),
        }
    };
    Ok(found["docs"].as_array().into_iter().flatten().map(hit).collect())
}

/// "1965" → "1965-01-01"; anything odd is nothing.
fn day(text: &str) -> String {
    let at = library::moment(text);
    if text.is_empty() || at == library::NEVER { String::new() } else { library::day(at) }
}

/// The description Open Library has for a work.
pub fn story(work: &str) -> Result<String> {
    let id = work.strip_prefix("/works/OL").and_then(|w| w.strip_suffix('W'));
    if !id.is_some_and(|i| !i.is_empty() && i.bytes().all(|b| b.is_ascii_digit())) {
        bail!("odd work");
    }
    let all = ask("OPEN_LIBRARY", "https://openlibrary.org", &format!("{work}.json"), &[])?;
    let d = &all["description"];
    // Notes about where it came from follow a line.
    let text = d.as_str().or(d["value"].as_str()).unwrap_or("");
    Ok(text.split("\n----------").next().unwrap_or("").trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_things() {
        assert_eq!(
            (day("1965"), day(""), day("June 1965")),
            ("1965-01-01".into(), String::new(), String::new())
        );
        assert_eq!(spoken(&["en".into(), "xx".into(), "ger".into()]), "English, German");
        let refused = |work| story(work).unwrap_err().to_string() == "odd work";
        assert!(refused("/works/OL1W/../x") && refused("/works/OLW"));
    }
}
