//! Looking up selected text: Wiktionary's definitions of a word and
//! Wikipedia's summary of a subject.

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::html::{self, Resolve};
use crate::net;

fn api(base: &str, title: &str) -> Result<Value> {
    let mut url = url::Url::parse(base)?;
    url.path_segments_mut()
        .map_err(|_| anyhow::anyhow!("bad address"))?
        .pop_if_empty()
        .push(&title.replace(' ', "_"));
    Ok(serde_json::from_slice(&net::get(url.as_str())?)?)
}

fn plain(fragment: &str) -> String {
    html::parse(
        fragment,
        &Resolve {
            image: &|s| s.into(),
            link: &|_| None,
        },
    )
    .text()
    .split_whitespace()
    .collect::<Vec<_>>()
    .join(" ")
}

pub fn lookup(q: &str) -> Result<Value> {
    let q = q
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_string();
    if q.is_empty() || q.chars().count() > 80 {
        bail!("select a word or a name to look up");
    }
    let mut failure = None;
    // English entries of the word in lower case (it may start a sentence),
    // or else as written (a name).
    let mut senses = vec![];
    if !q.contains(' ') {
        let mut words = vec![q.to_lowercase()];
        if q != words[0] {
            words.push(q.clone());
        }
        for word in words {
            match api(
                "https://en.wiktionary.org/api/rest_v1/page/definition/",
                &word,
            ) {
                Ok(v) => {
                    for part in v["en"].as_array().into_iter().flatten().take(4) {
                        let defs: Vec<String> = part["definitions"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|d| d["definition"].as_str().map(plain))
                            .filter(|d| !d.is_empty())
                            .take(5)
                            .collect();
                        if !defs.is_empty() {
                            senses.push(json!({ "part": part["partOfSpeech"], "defs": defs }));
                        }
                    }
                }
                Err(e) => failure = Some(e),
            }
            if !senses.is_empty() {
                break;
            }
        }
    }
    let wiki = match api("https://en.wikipedia.org/api/rest_v1/page/summary/", &q) {
        Ok(v) if v["extract"].as_str().is_some_and(|e| !e.is_empty()) => json!({
            "title": v["title"], "extract": v["extract"],
            "url": v["content_urls"]["desktop"]["page"],
        }),
        Ok(_) => Value::Null,
        Err(e) => {
            failure = Some(e);
            Value::Null
        }
    };
    if senses.is_empty() && wiki.is_null() {
        match failure {
            // A missing page answers 404; anything else is worth saying.
            Some(e) if !format!("{e}").contains("404") => return Err(e),
            _ => bail!("nothing found for “{q}”"),
        }
    }
    Ok(json!({ "word": q, "senses": senses, "wiki": wiki }))
}
