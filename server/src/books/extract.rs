//! What a file says about the book in it: title, authors, cover and so on.

use std::fs::File;
use std::os::unix::fs::FileExt;

use anyhow::{Context, Result, bail};

use super::comic::{Comic, picture};
use super::edit::{Change, authors, description, index, line, parts};
use super::opf::{Package, join};
use super::{audio, languages, library, pdf};
use crate::dom::{self, Dom};
use crate::zip::Zip;
use crate::{text, util};

/// The details, as far as there are some, and a picture for the cover.
#[derive(Default)]
pub struct Found {
    pub change: Change,
    pub cover: Option<Vec<u8>>,
}

/// More than any text about a book has.
const MOST: u64 = 64 << 20;

pub fn read(file: &File, kind: &str) -> Result<Found> {
    match kind {
        "epub" | "kepub" => epub(file.try_clone()?),
        "mobi" | "azw" | "azw3" | "prc" => mobi(file),
        "fb2" => fb2(file),
        "cbz" | "cbt" => comic(file.try_clone()?),
        "pdf" => pdf::read(file),
        "mp3" | "flac" | "ogg" | "opus" | "m4a" | "m4b" | "mp4" | "wav" => audio::read(file),
        _ => Ok(Found::default()),
    }
}

/// A part of a file, as far as it goes.
pub fn part(file: &File, at: u64, len: u64) -> Result<Vec<u8>> {
    let end = file.metadata()?.len();
    let len = len.min(end.saturating_sub(at));
    if len > MOST {
        bail!("too large to look into");
    }
    let mut data = vec![0; len as usize];
    file.read_exact_at(&mut data, at)?;
    Ok(data)
}

/// Text that is worth writing down.
pub fn some(text: &str) -> Option<String> {
    Some(line(text)).filter(|t| !t.is_empty())
}

/// Names of people from one field: "Austen, Jane; Twain, Mark". A single
/// comma turns the name around.
pub fn people(text: &str) -> Vec<String> {
    let mut all = vec![];
    for one in text.split(['&', ';']).map(line).filter(|p| !p.is_empty()) {
        match one.split(',').map(str::trim).collect::<Vec<_>>().as_slice() {
            [last, first]
                if !matches!(first.trim_end_matches('.'), "" | "Jr" | "Sr" | "II" | "III" | "IV" | "PhD") =>
            {
                all.push(format!("{first} {last}"));
            }
            [_, _] | [_] => all.push(one.trim_end_matches(',').to_string()),
            many => all.extend(many.iter().filter(|p| !p.is_empty()).map(|p| p.to_string())),
        }
    }
    all
}

/// Several names as the library keeps them, if there are some.
pub fn writers(names: Vec<String>) -> Option<Vec<String>> {
    let all = names.join(" & ");
    let unknown = matches!(all.trim().to_lowercase().as_str(), "" | "unknown");
    (!unknown).then(|| authors(&all))
}

/// "2024", "2024-02-29T00:00:00Z" …
pub fn date(text: &str) -> Option<i64> {
    Some(library::moment(text.trim())).filter(|at| *at > library::DATED)
}

pub fn codes(names: &[&str]) -> Option<Vec<String>> {
    let mut all: Vec<String> = vec![];
    for code in names.iter().filter_map(|n| languages::code(n)) {
        if code != "und" && !all.iter().any(|a| a == code) {
            all.push(code.into());
        }
    }
    (!all.is_empty()).then_some(all)
}

// -------------------------------------------------------------------- EPUB

fn epub(file: File) -> Result<Found> {
    let zip = Zip::of(file)?;
    let package = Package::read(&zip)?;
    let d = package.dom();
    let top = d.find(0, "metadata").unwrap_or(0);
    let all = |name: &str| -> Vec<u32> { d.descendants(top).filter(|i| d.name(*i) == name).collect() };
    let words = |name: &str| all(name).into_iter().find_map(|i| some(&d.text(i)));
    let metas = all("meta");
    // Library programs put their own name before: "program:series".
    let named = |name: &str| {
        let own = |n: &str| n.rsplit(':').next() == Some(name);
        let i = metas.iter().find(|i| d.attr(**i, "name").is_some_and(own))?;
        some(d.attr(*i, "content")?)
    };
    // EPUB 3 says things about things: <meta refines="#id" property="role">.
    let refined = |i: u32, property: &str| {
        let id = d.attr(i, "id")?;
        let about = |m: &&u32| {
            d.attr(**m, "property") == Some(property)
                && d.attr(**m, "refines").is_some_and(|r| r.strip_prefix('#') == Some(id))
        };
        metas.iter().find(about).and_then(|m| some(&d.text(*m)))
    };

    let mut c = Change { title: words("title"), publisher: words("publisher"), ..Change::default() };
    let creators = all("creator");
    let role = |i: u32| d.attr(i, "role").map(str::to_string).or_else(|| refined(i, "role"));
    let wrote: Vec<u32> = creators.iter().copied().filter(|i| role(*i).is_none_or(|r| r == "aut")).collect();
    let who = if wrote.is_empty() { &creators } else { &wrote };
    c.authors = writers(who.iter().flat_map(|i| people(&d.text(*i))).collect());
    c.comment = all("description").first().map(|i| description(&d.text(*i))).filter(|t| !t.is_empty());
    let tags = parts(&all("subject").iter().map(|i| d.text(*i)).collect::<Vec<_>>().join(","), ',');
    c.tags = (!tags.is_empty()).then_some(tags);
    let spoken: Vec<String> = all("language").iter().map(|i| d.text(*i)).collect();
    c.languages = codes(&spoken.iter().map(String::as_str).collect::<Vec<_>>());
    let dates = all("date");
    let published = dates.iter().find(|i| d.attr(**i, "event") == Some("publication")).or(dates.first());
    c.published = published.and_then(|i| date(&d.text(*i)));
    c.series = named("series");
    c.index = named("series_index").and_then(|n| index(&n));
    if c.series.is_none() {
        let set = metas.iter().find(|i| {
            d.attr(**i, "property") == Some("belongs-to-collection")
                && refined(**i, "collection-type").is_none_or(|t| t == "series")
        });
        c.series = set.and_then(|i| some(&d.text(*i)));
        c.index = set.and_then(|i| refined(*i, "group-position")).and_then(|n| index(&n));
    }
    let mut numbers: Vec<(String, String)> = vec![];
    for i in all("identifier") {
        let value = line(&d.text(i));
        let small = value.to_lowercase();
        let isbn = small.strip_prefix("urn:isbn:").or(small.strip_prefix("isbn:"));
        let digits =
            value.len() == 13 && value.starts_with("97") && value.bytes().all(|b| b.is_ascii_digit());
        let (kind, value) = match (d.attr(i, "scheme"), isbn) {
            (_, Some(n)) => ("isbn".to_string(), n.trim().to_uppercase()),
            (None, _) if digits => ("isbn".into(), value),
            (Some(kind), _) => (line(kind).to_lowercase().replace([',', '|', ':'], "-"), value),
            _ => continue,
        };
        // <identifier id="program_id" scheme="program"> is a number in somebody's library.
        let own = matches!(kind.as_str(), "" | "uuid" | "uri" | "url")
            || small.contains("uuid")
            || d.attr(i, "id").is_some_and(|id| id.strip_suffix("_id") == Some(&*kind));
        if !own && !value.is_empty() && !numbers.iter().any(|n| n.0 == kind) {
            numbers.push((kind, value));
        }
    }
    c.identifiers = (!numbers.is_empty()).then_some(numbers);
    let cover = cover(&zip, &package, &d, named("cover").as_deref());
    Ok(Found { change: c, cover })
}

/// The picture an EPUB shows as its cover.
fn cover(zip: &Zip, package: &Package, d: &Dom, named: Option<&str>) -> Option<Vec<u8>> {
    let drawn = |mime: &str| mime.starts_with("image/") && !mime.contains("svg");
    let items = || package.items.iter().filter(|i| drawn(&i.mime));
    let says =
        |i: &&super::opf::Item| i.properties.split(' ').any(|p| p == "cover-image") || i.id == "cover-image";
    let known = items().find(says).or_else(|| items().find(|i| Some(i.id.as_str()) == named));
    if let Some(data) = known.and_then(|i| zip.read(&i.path).ok()) {
        return Some(data);
    }
    // Or the picture on the page that is said to be the cover.
    let guide = d.descendants(0).find(|i| d.name(*i) == "reference" && d.attr(*i, "type") == Some("cover"));
    let page = guide.and_then(|i| d.attr(i, "href")).map(|to| join(&package.name, to));
    if let Some(page) = page {
        if picture(&page).is_some() {
            return zip.read(&page).ok();
        }
        let html = zip.read_text(&page).ok()?;
        let d = dom::parse(&html);
        let from = d.descendants(0).find_map(|i| match d.name(i) {
            "img" => d.attr(i, "src"),
            "image" => d.attr(i, "href").or(d.attr(i, "xlink:href")),
            _ => None,
        });
        if let Some(data) = from.and_then(|f| zip.read(&join(&page, f)).ok()) {
            return Some(data);
        }
    }
    let like = |i: &&super::opf::Item| i.path.to_lowercase().contains("cover");
    items().find(like).and_then(|i| zip.read(&i.path).ok())
}

// -------------------------------------------------------------------- MOBI

/// Kindle books: records behind a list of their places; the first one has the
/// details, as numbered fields.
fn mobi(file: &File) -> Result<Found> {
    let head = part(file, 0, 78 + 8 * 65_536)?;
    let number = |d: &[u8], at: usize, len: usize| -> Option<usize> {
        Some(d.get(at..at + len)?.iter().fold(0, |n, b| n << 8 | *b as usize))
    };
    let count = number(&head, 76, 2).context("cut short")?;
    let start = |i: usize| number(&head, 78 + 8 * i, 4).filter(|_| i < count);
    let record = |i: usize| -> Result<Vec<u8>> {
        let from = start(i).context("no such record")? as u64;
        let to = start(i + 1).map_or(file.metadata().map_or(0, |m| m.len()), |n| n as u64);
        part(file, from, to.saturating_sub(from))
    };
    let first = record(0)?;
    if first.get(16..20) != Some(b"MOBI") {
        bail!("no MOBI");
    }
    let utf8 = number(&first, 28, 4) == Some(65001);
    let text = |d: &[u8]| text::decode(d, Some(if utf8 { "utf-8" } else { "windows-1252" }));
    let mut fields: Vec<(usize, &[u8])> = vec![];
    let mut at = 16 + number(&first, 20, 4).unwrap_or(0);
    if number(&first, 128, 4).unwrap_or(0) & 0x40 != 0 && first.get(at..at + 4) == Some(b"EXTH") {
        let many = number(&first, at + 8, 4).unwrap_or(0);
        at += 12;
        while fields.len() < many.min(10_000)
            && let (Some(kind), Some(len)) = (number(&first, at, 4), number(&first, at + 4, 4))
            && let Some(data) = first.get(at + 8..at + len)
        {
            fields.push((kind, data));
            at += len;
        }
    }
    let all = |kind: usize| fields.iter().filter(move |f| f.0 == kind).map(|f| text(f.1)).collect::<Vec<_>>();
    let one = |kind: usize| all(kind).first().and_then(|t| some(t));
    let (from, len) = (number(&first, 84, 4).unwrap_or(0), number(&first, 88, 4).unwrap_or(0));
    let full = first.get(from..from + len.min(4096)).and_then(|t| some(&text(t)));
    let tags = parts(&all(105).join(","), ',');
    let change = Change {
        title: one(503).or(full),
        authors: writers(all(100).iter().flat_map(|a| people(a)).collect()),
        publisher: one(101),
        comment: all(103).first().map(|t| description(t)).filter(|t| !t.is_empty()),
        tags: (!tags.is_empty()).then_some(tags),
        published: one(106).and_then(|t| date(&t)),
        languages: one(524).and_then(|l| codes(&[&l])),
        identifiers: one(104).map(|n| vec![("isbn".into(), n)]),
        ..Change::default()
    };
    let field = |kind: usize| fields.iter().find(|f| f.0 == kind).and_then(|f| number(f.1, 0, 4));
    let picture = |offset: usize| {
        let data = record(number(&first, 108, 4)?.checked_add(offset)?).ok()?;
        let known = [&b"\xff\xd8\xff"[..], b"\x89PNG", b"BM"].iter().any(|m| data.starts_with(m));
        known.then_some(data)
    };
    let wanted = |offset: &usize| *offset != 0xffff_ffff;
    let cover = field(201).filter(wanted).or(field(202).filter(wanted)).and_then(picture);
    Ok(Found { change, cover })
}

// --------------------------------------------------------------------- FB2

fn fb2(file: &File) -> Result<Found> {
    let xml = text::decode(&part(file, 0, MOST)?, None);
    let d = dom::parse_xml(&xml);
    let info = d.find(0, "title-info").context("no FictionBook")?;
    let words = |top: u32, name: &str| d.find(top, name).and_then(|i| some(&d.text(i)));
    let mut names = vec![];
    for a in d.children(info).filter(|i| d.name(*i) == "author") {
        let all: Vec<String> =
            ["first-name", "middle-name", "last-name"].iter().filter_map(|n| words(a, n)).collect();
        let name = if all.is_empty() { words(a, "nickname").unwrap_or_default() } else { all.join(" ") };
        names.push(name.replace(',', " "));
    }
    let mut c = Change { title: words(info, "book-title"), authors: writers(names), ..Change::default() };
    let story = d.find(info, "annotation").map(|i| {
        let all = d.children(i).map(|p| d.text(p).trim().to_string()).filter(|t| !t.is_empty());
        all.collect::<Vec<_>>().join("\n\n")
    });
    c.comment = story.map(|t| description(&t)).filter(|t| !t.is_empty());
    c.languages = words(info, "lang").and_then(|l| codes(&[&l]));
    if let Some(s) = d.find(info, "sequence") {
        c.series = d.attr(s, "name").and_then(some);
        c.index = d.attr(s, "number").and_then(index);
    }
    if let Some(p) = d.find(0, "publish-info") {
        c.publisher = words(p, "publisher");
        c.published = words(p, "year").and_then(|y| date(&y));
        c.identifiers = words(p, "isbn").map(|n| vec![("isbn".into(), n)]);
    }
    let cover = d.find(info, "coverpage").and_then(|p| d.find(p, "image")).and_then(|i| {
        let to = d.attrs(i).iter().find(|a| a.0.ends_with("href"))?.1.strip_prefix('#')?.to_string();
        let same = |b: &u32| d.name(*b) == "binary" && d.attr(*b, "id") == Some(&to);
        let data = d.text(d.descendants(0).find(same)?);
        util::unb64(data.split_whitespace().collect::<String>())
    });
    Ok(Found { change: c, cover })
}

// ------------------------------------------------------------------ comics

fn comic(file: File) -> Result<Found> {
    let comic = Comic::open(file)?;
    let mut c = Change::default();
    if let Some(info) = comic.file("ComicInfo.xml") {
        let xml = text::decode(&info, None);
        let d = dom::parse_xml(&xml);
        let words = |name: &str| d.find(0, name).and_then(|i| some(&d.text(i)));
        c.title = words("Title");
        c.authors = words("Writer").and_then(|w| writers(w.split(',').map(str::to_string).collect()));
        c.comment = d.find(0, "Summary").map(|i| description(&d.text(i))).filter(|t| !t.is_empty());
        c.series = words("Series");
        c.index = words("Number").and_then(|n| index(&n));
        c.publisher = words("Publisher");
        c.languages = words("LanguageISO").and_then(|l| codes(&[&l]));
        let number = |name: &str| words(name).and_then(|n| n.parse::<u32>().ok()).filter(|n| *n > 0);
        c.published = number("Year").and_then(|y| {
            date(&format!("{y:04}-{:02}-{:02}", number("Month").unwrap_or(1), number("Day").unwrap_or(1)))
        });
    }
    // The first page is the cover; some start with a picture nobody can read.
    let cover = (0..3).find_map(|n| comic.page(n).ok().flatten()).map(|p| p.0);
    Ok(Found { change: c, cover })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zip::Writer;

    fn file(data: &[u8]) -> File {
        let file = crate::http::temporary(&std::env::temp_dir()).unwrap();
        file.write_all_at(data, 0).unwrap();
        file
    }

    #[test]
    fn names_of_people() {
        assert_eq!(people("Austen, Jane; Twain, Mark"), ["Jane Austen", "Mark Twain"]);
        assert_eq!(people("Martin Luther King, Jr. & A, B, C"), ["Martin Luther King, Jr.", "A", "B", "C"]);
        assert_eq!(people(" ;, ,&"), Vec::<String>::new());
        assert_eq!(writers(vec!["unknown".into()]), None);
    }

    #[test]
    fn books_describe_themselves() {
        let opf = "<package><metadata><dc:title> The  Book </dc:title><dc:creator id=\"a\">Doe, Jane</dc:creator>\
            <dc:creator id=\"b\">Tran Slator</dc:creator><meta refines=\"#b\" property=\"role\">trl</meta>\
            <dc:language>en-US</dc:language><dc:subject>A, b</dc:subject><dc:subject>B</dc:subject>\
            <dc:date>1999-05</dc:date><dc:identifier id=\"u\">urn:uuid:1</dc:identifier>\
            <dc:identifier id=\"lib_id\" opf:scheme=\"lib\">7</dc:identifier>\
            <dc:identifier>urn:isbn:9780141439600</dc:identifier><meta property=\"belongs-to-collection\" id=\"s\">Set</meta>\
            <meta refines=\"#s\" property=\"group-position\">2.5</meta><meta name=\"cover\" content=\"c\"/>\
            <dc:description>&lt;p&gt;Hi&lt;script&gt;x&lt;/script&gt;&lt;/p&gt;</dc:description></metadata>\
            <manifest><item id=\"c\" href=\"i/c.jpg\" media-type=\"image/jpeg\"/></manifest></package>";
        let mut zip = Writer::new(vec![]);
        zip.add(
            "META-INF/container.xml",
            b"<container><rootfiles><rootfile full-path=\"O/p.opf\"/></rootfiles></container>",
            true,
        )
        .unwrap();
        zip.add("O/p.opf", opf.as_bytes(), true).unwrap();
        zip.add("O/i/c.jpg", b"picture", false).unwrap();
        let found = read(&file(&zip.finish().unwrap()), "epub").unwrap();
        let c = found.change;
        assert_eq!((c.title.as_deref(), c.authors), (Some("The Book"), Some(vec!["Jane Doe".into()])));
        assert_eq!((c.series.as_deref(), c.index), (Some("Set"), Some(2.5)));
        assert_eq!((c.languages, c.tags), (Some(vec!["eng".into()]), Some(vec!["A".into(), "b".into()])));
        assert_eq!(c.identifiers, Some(vec![("isbn".into(), "9780141439600".into())]));
        assert_eq!((c.comment.as_deref(), c.published), (Some("<p>Hi</p>"), date("1999-05-01")));
        assert_eq!(found.cover.as_deref(), Some(&b"picture"[..]));
        for kind in ["epub", "mobi", "fb2", "cbz", "cbt", "pdf", "mp3", "m4b", "ogg", "flac", "wav"] {
            for odd in [
                &b""[..],
                b"PK\x05\x06",
                &[0; 700],
                b"%PDF-1.4 trailer << /Info 1 0 R",
                b"ID3\x04\0\0\x7f\x7f\x7f\x7f",
                b"OggS",
            ] {
                let _ = read(&file(odd), kind);
            }
        }
    }

    #[test]
    fn fiction_book() {
        let xml = "<?xml version=\"1.0\"?><FictionBook><description><title-info><author><first-name>A</first-name>\
            <last-name>B</last-name></author><book-title>T</book-title><annotation><p>One</p><p>Two</p></annotation>\
            <coverpage><image l:href=\"#c.jpg\"/></coverpage><lang>ru</lang><sequence name=\"S\" number=\"3\"/></title-info>\
            </description><binary id=\"c.jpg\">cGlj\n dHVyZQ==</binary></FictionBook>";
        let found = read(&file(xml.as_bytes()), "fb2").unwrap();
        assert_eq!(found.cover.as_deref(), Some(&b"picture"[..]));
        assert_eq!((found.change.authors, found.change.index), (Some(vec!["A B".into()]), Some(3.0)));
        assert_eq!(found.change.comment.as_deref(), Some("One\n\nTwo"));
    }
}
