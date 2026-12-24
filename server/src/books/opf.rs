//! The package file of an EPUB (OPF): what a book says about itself, what it
//! is made of and in which order.

use std::fs::File;
use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::types::Value;
use serde_json::json;

use super::languages;
use super::library::{Book, Column, moment, stamp};
use super::tags::{Kind, pieces};
use crate::add;
use crate::dom::{self, Dom};
use crate::html::esc;
use crate::zip::Zip;
use crate::{text, util};

/// A file of the book.
pub struct Item {
    pub id: String,
    /// Its name in the archive.
    pub path: String,
    pub mime: String,
    pub properties: String,
}

impl Item {
    pub fn page(&self) -> bool {
        matches!(self.mime.as_str(), "application/xhtml+xml" | "text/html" | "text/x-oeb1-document")
    }
}

pub struct Package {
    /// Its own name in the archive.
    pub name: String,
    pub text: String,
    pub items: Vec<Item>,
    /// The pages in reading order, as places in `items`.
    pub spine: Vec<usize>,
}

/// Where a link inside the archive leads: "a/b.xhtml" and "../c%20d.png#e" make
/// "c d.png".
pub fn join(from: &str, to: &str) -> String {
    let to = util::decode(to.split(['#', '?']).next().unwrap_or(""));
    let mut parts: Vec<&str> = match to.starts_with('/') {
        true => vec![],
        false => from.rsplit_once('/').map_or(vec![], |f| f.0.split('/').collect()),
    };
    for part in to.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()),
            _ => parts.push(part),
        }
    }
    parts.join("/")
}

fn package(zip: &Zip) -> Result<(String, String)> {
    let container = text::decode(&zip.read("META-INF/container.xml")?, None);
    let d = dom::parse_xml(&container);
    let name =
        d.find(0, "rootfile").and_then(|r| d.attr(r, "full-path")).context("the book names no package")?;
    Ok((name.to_string(), text::decode(&zip.read(name)?, None)))
}

impl Package {
    pub fn read(zip: &Zip) -> Result<Package> {
        let (name, text) = package(zip)?;
        let d = dom::parse_xml(&text);
        let all = |inside: &str, what: &'static str| {
            let top = d.find(0, inside);
            let list: Vec<u32> =
                top.map_or(vec![], |t| d.children(t).filter(|i| d.name(*i) == what).collect());
            list
        };
        let get = |i: u32, name: &str| d.attr(i, name).unwrap_or("").to_string();
        let items: Vec<Item> = all("manifest", "item")
            .into_iter()
            .map(|i| {
                let (id, mime, properties) = (get(i, "id"), get(i, "media-type"), get(i, "properties"));
                Item { id, path: join(&name, &get(i, "href")), mime, properties }
            })
            .collect();
        let places: std::collections::HashMap<&str, usize> =
            items.iter().enumerate().map(|(n, i)| (i.id.as_str(), n)).collect();
        let spine = all("spine", "itemref");
        let spine = spine.into_iter().filter_map(|r| places.get(d.attr(r, "idref")?).copied()).collect();
        Ok(Package { name, spine, items, text })
    }

    pub fn dom(&self) -> Dom<'_> {
        dom::parse_xml(&self.text)
    }
}

/// Whether the pages of a book are laid out like pictures. An archive that is
/// damaged is an error, a missing one is not.
pub fn fixed_layout(path: &Path) -> Result<bool> {
    let Ok(file) = File::open(path) else { return Ok(false) };
    let zip = Zip::of(file)?;
    let Ok((_, text)) = package(&zip) else { return Ok(false) };
    // Most books can do without a closer look.
    if !text.contains("pre-paginated") {
        return Ok(false);
    }
    let d = dom::parse_xml(&text);
    let says = |i| d.attr(i, "property") == Some("rendition:layout") && d.text(i).trim() == "pre-paginated";
    Ok(d.descendants(0).any(|i| d.name(i) == "meta" && says(i)))
}

/// The package with the library's words in place of the book's own. What only
/// the book knows stays: which picture is its cover, how its pages are laid
/// out, and the number its fonts may be locked with.
pub fn rewritten(opf: &str, b: &Book, columns: &[(Column, Vec<Value>)]) -> Option<String> {
    let (mut at, mut start, mut keep) = (0, None, None);
    let (mut unique, mut prefix, mut tag) = (String::new(), "", String::new());
    let mut kept = vec![];
    for p in pieces(opf) {
        let end = at + p.text.len();
        match p.kind {
            Kind::Open if p.name == "package" => unique = p.attr("unique-identifier").unwrap_or_default(),
            Kind::Open | Kind::Empty if p.name == "metadata" && start.is_none() => {
                start = Some(at);
                prefix = p.prefix();
                tag = p.text.trim_end_matches(['/', '>']).to_string();
            }
            Kind::Open | Kind::Empty if start.is_some() && keep.is_none() => {
                let has = |name: &str, value: &str| p.attr(name).is_some_and(|a| a.starts_with(value));
                let own = match p.name {
                    "meta" => has("name", "cover") || has("property", "rendition:"),
                    "identifier" => !unique.is_empty() && p.attr("id").as_ref() == Some(&unique),
                    _ => false,
                };
                match p.kind {
                    Kind::Empty if own => kept.push(p.text),
                    Kind::Open if own => keep = Some((at, p.name)),
                    _ => {}
                }
            }
            Kind::Close if keep.is_some_and(|k| k.1 == p.name) => {
                kept.extend(keep.take().map(|k| &opf[k.0..end]));
            }
            _ => {}
        }
        if let Some(from) =
            start.filter(|_| p.name == "metadata" && matches!(p.kind, Kind::Close | Kind::Empty))
        {
            for (name, space) in
                [("dc", "http://purl.org/dc/elements/1.1/"), ("opf", "http://www.idpf.org/2007/opf")]
            {
                if !tag.contains(&format!("xmlns:{name}=")) {
                    add!(tag, " xmlns:{name}=\"{space}\"");
                }
            }
            let words = words(b, columns, prefix);
            let (before, after) = (&opf[..from], &opf[end..]);
            return Some(format!("{before}{tag}>{words}{}</{prefix}metadata>{after}", kept.concat()));
        }
        at = end;
    }
    None
}

/// The library's words about a book, as Calibre writes them.
fn words(b: &Book, columns: &[(Column, Vec<Value>)], prefix: &str) -> String {
    let time = |at: i64| stamp(at)[..19].replace(' ', "T");
    let mut out = format!(
        "<dc:identifier id=\"calibre_id\" opf:scheme=\"calibre\">{}</dc:identifier>\
         <dc:identifier id=\"uuid_id\" opf:scheme=\"uuid\">{}</dc:identifier>",
        b.id,
        esc(&b.uuid)
    );
    for (kind, value) in &b.identifiers {
        add!(out, "<dc:identifier opf:scheme=\"{}\">{}</dc:identifier>", esc(kind), esc(value));
    }
    add!(out, "<dc:title>{}</dc:title>", esc(&b.title));
    for a in &b.authors {
        let (sort, name) = (esc(&b.author_sort), esc(&a.name));
        add!(out, "<dc:creator opf:file-as=\"{sort}\" opf:role=\"aut\">{name}</dc:creator>");
    }
    add!(out, "<dc:date>{}</dc:date>", time(b.published));
    if let Some(text) = b.comment.as_ref().filter(|c| !c.is_empty()) {
        add!(out, "<dc:description>{}</dc:description>", esc(text));
    }
    for p in &b.publishers {
        add!(out, "<dc:publisher>{}</dc:publisher>", esc(&p.name));
    }
    for l in b.languages.iter().map(String::as_str).chain(b.languages.is_empty().then_some("eng")) {
        let two = languages::two(l);
        add!(out, "<dc:language>{}</dc:language>", esc(if two.is_empty() { l } else { two }));
    }
    for t in &b.tags {
        add!(out, "<dc:subject>{}</dc:subject>", esc(&t.name));
    }
    let mut meta = |name: &str, content: &str| {
        add!(out, "<{prefix}meta name=\"calibre:{}\" content=\"{}\"/>", esc(name), esc(content));
    };
    let links: serde_json::Map<String, serde_json::Value> =
        b.authors.iter().map(|a| (a.name.clone(), "".into())).collect();
    meta("author_link_map", &json!(links).to_string());
    if let Some(s) = &b.series {
        meta("series", &s.name);
        meta("series_index", &format!("{:?}", b.index));
    }
    if let Some(r) = b.rating.filter(|r| *r > 0) {
        meta("rating", &r.to_string());
    }
    meta("timestamp", &time(b.added));
    meta("title_sort", &b.sort);
    for (n, (c, values)) in columns.iter().enumerate() {
        meta(&format!("user_metadata:#{}", c.label), &column(c, values, n).to_string());
    }
    out
}

/// A column and its value the way Calibre's own exports describe it.
fn column(c: &Column, values: &[Value], place: usize) -> serde_json::Value {
    let plain = |v: &Value| match v {
        Value::Text(t) if c.kind == "datetime" => {
            let at = stamp(moment(t))[..19].replace(' ', "T") + "+00:00";
            json!({"__class__": "datetime.datetime", "__value__": at})
        }
        Value::Integer(n) if c.kind == "bool" => json!(*n != 0),
        Value::Integer(n) => json!(n),
        Value::Real(x) => json!(x),
        Value::Text(t) => json!(t),
        _ => serde_json::Value::Null,
    };
    let value = match c.multiple {
        true if !values.is_empty() => values.iter().map(plain).collect(),
        _ => values.first().map_or(serde_json::Value::Null, plain),
    };
    let several = json!({"cache_to_list": "|", "ui_to_list": ",", "list_to_ui": ", "});
    json!({
        "table": format!("custom_column_{}", c.id),
        "column": "value",
        "datatype": c.kind,
        "is_multiple": if c.multiple { json!("|") } else { serde_json::Value::Null },
        "kind": "field",
        "name": c.name,
        "search_terms": [format!("#{}", c.label)],
        "label": c.label,
        "colnum": c.id,
        "display": c.display,
        "is_custom": true,
        "is_category": matches!(c.kind.as_str(), "text" | "rating" | "enumeration"),
        "link_column": "value",
        "category_sort": "value",
        "is_csp": false,
        "is_editable": c.editable,
        "rec_index": place + 22,
        "#value#": value,
        "#extra#": null,
        "is_multiple2": if c.multiple { several } else { json!({}) },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(join("a/b/c.opf", "../d%20e.png#f"), "a/d e.png");
        assert_eq!(join("c.opf", "../../x"), "x");
        assert_eq!(join("a/c.opf", "/x/./y?z"), "x/y");
        assert_eq!(join("a/c.opf", "%zz%"), "a/%zz%");
    }

    #[test]
    fn metadata() {
        let opf = "<?xml version=\"1.0\"?><opf:package unique-identifier=\"u\"><opf:metadata xmlns:dc=\"x\">\
            <dc:title>Old</dc:title><dc:identifier id=\"u\">urn:1</dc:identifier><dc:identifier>2</dc:identifier>\
            <opf:meta name=\"cover\" content=\"c\"/><opf:meta property=\"rendition:layout\">x</opf:meta></opf:metadata>\
            <opf:manifest/></opf:package>";
        let book = Book { id: 7, title: "A <b> & c".into(), ..Book::default() };
        let new = rewritten(opf, &book, &[]).unwrap();
        assert!(new.starts_with("<?xml version=\"1.0\"?><opf:package unique-identifier=\"u\"><opf:metadata xmlns:dc=\"x\" xmlns:opf="));
        assert!(new.contains("<dc:title>A &lt;b&gt; &amp; c</dc:title>") && !new.contains("Old"));
        assert!(new.ends_with(
            "<dc:identifier id=\"u\">urn:1</dc:identifier><opf:meta name=\"cover\" content=\"c\"/>\
             <opf:meta property=\"rendition:layout\">x</opf:meta></opf:metadata><opf:manifest/></opf:package>"
        ));
        assert!(rewritten("<package/>", &book, &[]).is_none());
        let empty = rewritten("<package><metadata/><manifest/></package>", &book, &[]).unwrap();
        assert!(empty.ends_with("</metadata><manifest/></package>"));
    }
}
