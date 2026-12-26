//! Looking up selected text: in the dictionary beside the library when there
//! is one, else Wiktionary's definitions of a word and Wikipedia's summary of
//! a subject.

use std::path::Path;

use anyhow::{Result, bail};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::book::words;
use crate::{db, markup, net};

pub struct Found {
    pub word: String,
    /// Part of speech and its definitions.
    pub senses: Vec<(String, Vec<String>)>,
    /// Title, summary and address of the encyclopedia article.
    pub wiki: Option<(String, String, String)>,
}

fn api(base: &str, title: &str) -> Result<Value> {
    let mut url = base.to_string();
    net::encode(&mut url, &title.replace(' ', "_"));
    Ok(serde_json::from_slice(&net::get(&url)?)?)
}

fn definitions(word: &str) -> Result<Vec<(String, Vec<String>)>> {
    let base = "https://en.wiktionary.org/api/rest_v1/page/definition/";
    let v = api(base, word)?;
    let parts = v["en"].as_array().into_iter().flatten().take(4);
    let senses = parts.map(|part| {
        let all = part["definitions"].as_array().into_iter().flatten();
        let texts = all.filter_map(|d| {
            // Meanings within a meaning come again on their own.
            let own = d["definition"].as_str()?.split("<ol").next()?;
            Some(words(&markup::plain(own)))
        });
        let kind = part["partOfSpeech"].as_str().unwrap_or("").to_string();
        (kind, texts.filter(|d| !d.is_empty()).take(5).collect())
    });
    Ok(senses.filter(|s: &(_, Vec<_>)| !s.1.is_empty()).collect())
}

/// Endings of words, and what stands there in a dictionary; the first one that
/// leads to a word is taken.
const ENDINGS: [(&str, &str); 17] = [
    ("'s", ""),
    ("ies", "y"),
    ("sses", "ss"),
    ("shes", "sh"),
    ("ches", "ch"),
    ("xes", "x"),
    ("s", ""),
    ("es", ""),
    ("ied", "y"),
    ("ed", "e"),
    ("ed", ""),
    ("ing", "e"),
    ("ing", ""),
    ("est", "e"),
    ("est", ""),
    ("er", "e"),
    ("er", ""),
];

/// What `scripts/dictionary.py` wrote about a word, or the word it is a form of.
fn offline(file: &Path, word: &str) -> Option<Found> {
    let db = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let key = word.replace('’', "'").to_lowercase();
    let mut senses: Vec<(String, Vec<String>)> = vec![];
    let mut add = |of: &str, only: Option<String>| -> rusqlite::Result<bool> {
        let sql =
            "SELECT word, kind, meanings FROM words WHERE key = ?1 AND kind = ifnull(?2, kind)";
        let mut stmt = db.prepare_cached(sql)?;
        let mut rows = stmt.query((of, only))?;
        let mut all: Vec<(String, Vec<String>)> = vec![];
        while let Some(row) = rows.next()? {
            let (word, kind, text): (String, String, String) =
                (row.get(0)?, row.get(1)?, row.get(2)?);
            let head = if of == key {
                kind
            } else {
                format!("{word}: {kind}")
            };
            all.push((head, text.lines().map(Into::into).collect()));
        }
        // What it means most often comes first.
        all.sort_by_key(|one| std::cmp::Reverse(one.1.len()));
        let any = !all.is_empty();
        senses.append(&mut all);
        Ok(any)
    };
    let mut known = false;
    let sql = "SELECT word, kind FROM forms WHERE form = ?";
    let mut stmt = db.prepare(sql).ok()?;
    let forms = stmt.query_map([&key], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)));
    for (of, kind) in forms.ok()?.flatten() {
        known |= add(&of.to_lowercase(), Some(kind)).ok()?;
    }
    known |= add(&key, None).ok()?;
    for (end, instead) in ENDINGS.iter().filter(|_| !known) {
        let Some(stem) = key.strip_suffix(end).filter(|s| s.len() > 1) else {
            continue;
        };
        if add(&format!("{stem}{instead}"), None).ok()? {
            break;
        }
    }
    let word = word.to_string();
    (!senses.is_empty()).then_some(Found {
        word,
        senses,
        wiki: None,
    })
}

pub fn lookup(q: &str) -> Result<Found> {
    let word = words(q);
    let word = word
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_string();
    if word.is_empty() || word.chars().count() > 80 {
        bail!("select a word or a name to look up");
    }
    if let Some(found) = offline(&db::data_dir().join("english.dict"), &word) {
        return Ok(found);
    }
    let mut failure = None;
    let mut senses = vec![];
    if !word.contains(' ') {
        // In lower case first (it may start a sentence), then as written (a name).
        let mut tries = vec![word.to_lowercase(), word.clone()];
        tries.dedup();
        for word in tries {
            match definitions(&word) {
                Ok(found) => senses = found,
                Err(e) => failure = Some(e),
            }
            if !senses.is_empty() {
                break;
            }
        }
    }
    let mut wiki = None;
    match api("https://en.wikipedia.org/api/rest_v1/page/summary/", &word) {
        Ok(v) => {
            let text = |v: &Value| v.as_str().unwrap_or("").to_string();
            let page = &v["content_urls"]["desktop"]["page"];
            let found = (text(&v["title"]), text(&v["extract"]), text(page));
            wiki = Some(found).filter(|w| !w.1.is_empty());
        }
        Err(e) => failure = Some(e),
    }
    if senses.is_empty() && wiki.is_none() {
        // A missing page answers 404; anything else is worth saying.
        let missing = |e: &anyhow::Error| {
            let refused = e.downcast_ref::<net::Refused>();
            refused.is_some_and(|r| r.0 == 404)
        };
        match failure {
            Some(e) if !missing(&e) => return Err(e),
            _ => bail!("nothing found for “{word}”"),
        }
    }
    Ok(Found { word, senses, wiki })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_words_by_their_forms() {
        let file = std::env::temp_dir().join(format!("words-{}.dict", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let db = Connection::open(&file).unwrap();
        db.execute_batch(
            "CREATE TABLE words(key TEXT, word TEXT, kind TEXT, meanings TEXT, PRIMARY KEY(key, word, kind));
             CREATE TABLE forms(form TEXT, word TEXT, kind TEXT, PRIMARY KEY(form, word, kind));
             INSERT INTO words VALUES ('run', 'run', 'Noun', 'a score'), ('run', 'run', 'Verb', 'move fast\nflow'),
                 ('running', 'running', 'Noun', 'the act'), ('hope', 'hope', 'Verb', 'wish'), ('hop', 'hop', 'Verb', 'jump'),
                 ('city', 'city', 'Noun', 'a large town'), ('paris', 'Paris', 'Noun', 'a city');
             INSERT INTO forms VALUES ('ran', 'run', 'Verb'), ('running', 'run', 'Verb');",
        )
        .unwrap();
        let look = |word: &str| {
            let found = offline(&file, word).map_or(vec![], |f| f.senses);
            let all = found
                .iter()
                .map(|(head, all)| format!("{head} {}", all.len()));
            all.collect::<Vec<_>>().join(", ")
        };
        assert_eq!(look("run"), "Verb 2, Noun 1");
        assert_eq!(look("Ran"), "run: Verb 2");
        assert_eq!(look("running"), "run: Verb 2, Noun 1");
        assert_eq!(look("hoped"), "hope: Verb 1");
        assert_eq!(look("cities"), "city: Noun 1");
        assert_eq!(look("Paris’s"), "Paris: Noun 1");
        assert_eq!(look("s"), "");
        assert_eq!(look("nothing"), "");
        std::fs::remove_file(&file).unwrap();
        assert!(offline(&file, "run").is_none());
    }
}
