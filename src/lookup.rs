//! Looking up selected text: Wiktionary's definitions of a word and
//! Wikipedia's summary of a subject.

use anyhow::{Result, bail};
use serde_json::Value;

use crate::book::words;
use crate::{markup, net};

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

pub fn lookup(q: &str) -> Result<Found> {
    let word = words(q);
    let word = word
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_string();
    if word.is_empty() || word.chars().count() > 80 {
        bail!("select a word or a name to look up");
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
