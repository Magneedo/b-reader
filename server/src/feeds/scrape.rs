//! Gets articles out of pages and data that are no feeds, and full texts.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, params_from_iter, types::Value as Sql};

use super::ask::{self, Web};
use super::conf::Val;
use super::parse::{self, Found, Item};
use super::pure::{self, pure};
use super::store::Feed;
use super::xpath::{self, Expr, Page, Value};
use super::{Site, escape, lock, plain, query, view};
use crate::client::Reply;
use crate::dom::{self, Dom};
use crate::time::{self, Zone};
use crate::{add, readable, util};

/// One article as the page has it.
#[derive(Default)]
struct Raw {
    title: String,
    content: String,
    link: String,
    author: String,
    when: String,
    picture: String,
    tags: Vec<String>,
    id: String,
    /// Address, type and size.
    files: Vec<[String; 3]>,
}

/// The longest full text before it is cleaned.
const MOST: usize = 16 << 20;

/// Where a JSON Feed has everything.
const USUAL: [(&str, &str); 10] = [
    ("feedTitle", "title"),
    ("item", "items"),
    ("itemTitle", "title"),
    ("itemContent", "content_html"),
    ("itemUri", "url"),
    ("itemTimestamp", "date_published"),
    ("itemThumbnail", "image"),
    ("itemCategories", "tags"),
    ("itemUid", "id"),
    ("itemAttachment", "attachments"),
];

/// Reads what is no feed. It is written as one first, so that articles get
/// their ids and texts by the same rules as all others.
pub fn feed(feed: &Feed, reply: &Reply, zone: &Zone) -> Result<Found> {
    let (body, from) = (reply.text(), reply.url.to_string());
    let format = |set: &Val| set.get("itemTimeFormat").text();
    let (title, icon, base, all, format) = match feed.kind {
        10 | 15 => {
            let set = feed.attrs.get("xpath");
            let dom = if feed.kind == 15 { dom::parse_mixed(&body) } else { dom::parse(&body) };
            let page = Page::new(&dom);
            let base = page.line(&xpath::read("//base/@href")?, (0, 0))?;
            let title = path(set, "feedTitle")?.and_then(|p| page.line(&p, (0, 0)).ok()).unwrap_or_default();
            (title, String::new(), base, from_page(&page, set, feed.kind == 15)?, format(set))
        }
        kind => {
            let json = if kind == 35 {
                in_page(&body, &feed.attrs.get("xPathToJson").text())?
            } else {
                Val::from_json(body.trim()).context("the answer is not JSON")?
            };
            let set = feed.attrs.get("json_dotnotation");
            let (title, icon, all) = from_json(&json, |name| match kind {
                25 => USUAL.iter().find(|u| u.0 == name).map_or(String::new(), |u| u.1.into()),
                _ => set.get(name).text(),
            })?;
            (title, icon, String::new(), all, if kind == 25 { String::new() } else { format(set) })
        }
    };
    let own = || feed.name.clone();
    let title = if title.is_empty() { own() } else { escape(&title) };
    let mut out = String::from(
        "<rss version=\"2.0\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:media=\"http://search.yahoo.com/mrss/\"",
    );
    if feed.kind == 10 || !base.is_empty() {
        add!(out, " xml:base=\"{}\"", escape(if base.is_empty() { &from } else { &base }));
    }
    add!(out, "><channel><title>{title}</title>");
    add!(out, "<link>{}</link>", escape(&from));
    if !icon.is_empty() {
        add!(out, "<image><url>{}</url></image>", escape(&icon));
    }
    for one in all {
        one.write(&mut out, &from, &format, zone);
    }
    out.push_str("</channel></rss>");
    parse::feed(&out, &from, zone).context("nothing could be read")
}

impl Raw {
    fn write(self, out: &mut String, from: &str, format: &str, zone: &Zone) {
        let id = match &*self.id {
            "" | "0" => format!(
                "urn:sha1:{}",
                util::sha1([&*self.title, &self.content, &self.link].concat().as_bytes())
            ),
            id => id.to_string(),
        };
        let title = if self.title.trim().is_empty() { &id } else { &self.title };
        let link = if self.link.is_empty() { from } else { &self.link };
        add!(out, "<item><title>{}</title><link>{}</link>", escape(title), escape(link));
        // Escaped letters bring a ";" of their own.
        let sign = if self.author.contains([';', '&', '<', '>', '"']) { ';' } else { ',' };
        for name in self.author.split(sign).map(str::trim).filter(|n| !n.is_empty()) {
            add!(out, "<dc:creator>{}</dc:creator>", escape(name));
        }
        for tag in &self.tags {
            add!(out, "<category>{}</category>", escape(tag));
        }
        if !self.picture.is_empty() {
            let url = escape(&self.picture);
            add!(out, "<media:thumbnail url=\"{url}\"/><media:content url=\"{url}\" medium=\"image\"/>");
        }
        for [url, kind, size] in self.files.iter().filter(|f| f[0] != self.picture) {
            let size = size.parse::<f64>().unwrap_or(0.0) as i64;
            add!(out, "<media:content url=\"{}\" type=\"{}\"", escape(url), escape(kind));
            if size > 0 {
                add!(out, " length=\"{size}\"");
            }
            out.push_str("/>");
        }
        let when = self.when.trim();
        let short =
            if format == "U" && when.len() > 10 { when.get(..when.len() - 3).unwrap_or(when) } else { when };
        let known = moment(format, short, zone, time::now()).or_else(|| ago(when, zone, time::now()));
        let when = known.map_or(escape(when), |at| time::mail(at, 0));
        add!(out, "<pubDate>{when}</pubDate><guid isPermaLink=\"false\">{}</guid>", escape(&id));
        add!(out, "<description>{}</description></item>", escape(&self.content));
    }
}

/// A path out of the settings.
fn path(set: &Val, name: &str) -> Result<Option<Expr>> {
    let text = set.get(name).text();
    if text.trim().is_empty() {
        return Ok(None);
    }
    xpath::read(&text).with_context(|| format!("{name} is wrong")).map(Some)
}

fn from_page(page: &Page, set: &Val, xml: bool) -> Result<Vec<Raw>> {
    let item = xpath::read(&set.get("item").text()).context("the path to the articles is wrong")?;
    let Value::Nodes(nodes) = page.ask(&item, (0, 0))? else {
        bail!("the path to the articles leads to none")
    };
    if nodes.is_empty() {
        bail!("the page has no articles where they should be");
    }
    let names = ["itemTitle", "itemUri", "itemAuthor", "itemTimestamp", "itemThumbnail", "itemUid"];
    let paths = names.into_iter().map(|n| path(set, n)).collect::<Result<Vec<_>>>()?;
    let (content, tags) = (path(set, "itemContent")?, path(set, "itemCategories")?);
    let mut all = vec![];
    for at in nodes {
        let line = |p: &Option<Expr>| p.as_ref().and_then(|p| page.line(p, at).ok()).unwrap_or_default();
        let ask = |p: &Option<Expr>| p.as_ref().and_then(|p| page.ask(p, at).ok());
        let mut one = Raw {
            title: line(&paths[0]),
            link: line(&paths[1]),
            author: line(&paths[2]),
            when: line(&paths[3]),
            picture: line(&paths[4]),
            id: line(&paths[5]),
            ..Raw::default()
        };
        match ask(&content) {
            Some(Value::Nodes(found)) => {
                for (i, _) in found.into_iter().filter(|f| f.1 == 0) {
                    pure::outer(&mut one.content, page.dom, i, &HashSet::new(), xml);
                    one.content.push('\n');
                }
            }
            Some(Value::Text(text)) => one.content = text,
            Some(Value::Truth(true)) => one.content = "1".into(),
            _ => {}
        }
        match ask(&tags) {
            Some(Value::Nodes(found)) => {
                one.tags = found.into_iter().filter_map(|f| page.said(f).ok()).collect()
            }
            Some(Value::Text(text)) if !text.is_empty() => one.tags = vec![text],
            _ => {}
        }
        if !(one.title.is_empty() && one.content.is_empty() && one.link.is_empty()) {
            all.push(one);
        }
    }
    Ok(all)
}

/// JSON that a page carries, for example in a script element.
fn in_page(html: &str, path: &str) -> Result<Val> {
    let dom = dom::parse(html);
    let page = Page::new(&dom);
    let json = match page.ask(&xpath::read(path).context("the path to the data is wrong")?, (0, 0))? {
        Value::Text(text) => Val::from_json(text.trim()),
        Value::Nodes(all) => {
            let parts = all.into_iter().filter_map(|at| Val::from_json(page.said(at).ok()?.trim()));
            let parts: Vec<Val> = parts.filter(|v| matches!(v, Val::Map(_))).collect();
            Some(parts).filter(|p| !p.is_empty()).map(Val::from)
        }
        _ => None,
    };
    json.context("the page has no data where it should be")
}

fn from_json(json: &Val, path: impl Fn(&str) -> String) -> Result<(String, String, Vec<Raw>)> {
    let text = |from: &Val, name: &str| match path(name) {
        path if path.trim().is_empty() => String::new(),
        path => at(from, &path).text(),
    };
    let items = at(json, &path("item"));
    if path("item").is_empty() || items.map().is_empty() {
        bail!("the data has no articles where they should be");
    }
    let standard = path("itemAttachment") == "attachments";
    let mut all = vec![];
    for item in items.items() {
        let mut one = Raw {
            title: text(item, "itemTitle"),
            content: text(item, "itemContent"),
            link: text(item, "itemUri"),
            author: text(item, "itemAuthor"),
            when: text(item, "itemTimestamp"),
            picture: text(item, "itemThumbnail"),
            id: text(item, "itemUid"),
            ..Raw::default()
        };
        if standard && one.content.is_empty() {
            one.content = pure::text(item.get("content_text").str()).replace('\n', "<br>\n");
        }
        if matches!(&*one.link, "" | "0") {
            continue;
        }
        let tags = path("itemCategories");
        if !tags.trim().is_empty() {
            one.tags = match &*at(item, &tags) {
                Val::Str(tag) => vec![tag.clone()],
                tags => tags.items().map(|t| t.str().to_string()).collect(),
            };
            one.tags.retain(|t| !t.is_empty());
        }
        if standard {
            let files = item.get("attachments").items();
            let files = files.map(|f| ["url", "mime_type", "size_in_bytes"].map(|n| f.get(n).text()));
            one.files = files.filter(|f| !f[0].is_empty()).collect();
        }
        all.push(one);
    }
    let icon =
        if standard { [json.get("icon"), json.get("favicon")].map(Val::text) } else { Default::default() };
    let icon = icon.into_iter().find(|i| !i.is_empty()).unwrap_or_default();
    Ok((text(json, "feedTitle"), icon, all))
}

/// What a path like `user.names[0]` leads to. Quotes hold fixed text, "&" joins.
fn at<'a>(json: &'a Val, path: &str) -> Cow<'a, Val> {
    let path = path.trim();
    if matches!(path, "" | "." | "$") {
        return Cow::Borrowed(json);
    }
    let mut parts = vec![String::new()];
    let mut quote = None;
    for c in path.chars() {
        quote = match quote {
            Some(q) if q == c => None,
            None if "'\"".contains(c) => Some(c),
            quote => quote,
        };
        if c == '&' && quote.is_none() {
            parts.push(String::new())
        } else {
            parts.last_mut().unwrap().push(c)
        }
    }
    let fixed = |part: &str| {
        ['"', '\''].iter().find_map(|q| part.strip_prefix(*q)?.strip_suffix(*q)).map(str::to_string)
    };
    if parts.len() > 1 {
        let part = |p: &String| fixed(p.trim()).unwrap_or_else(|| at(json, p).text());
        return Cow::Owned(Val::Str(parts.iter().map(part).collect()));
    }
    if let Some(text) = fixed(path) {
        return Cow::Owned(Val::Str(text));
    }
    if !json.get(path).is_null() {
        return Cow::Borrowed(json.get(path));
    }
    let keys = path.split(['.', '[']).map(|k| k.strip_suffix(']').unwrap_or(k)).filter(|k| !k.is_empty());
    Cow::Borrowed(keys.fold(json, |json, key| json.get(key)))
}

/// Reads a date in a format as PHP writes them. What the format leaves out is
/// now, or 0 behind a "!" or "|".
fn moment(format: &str, text: &str, zone: &Zone, now: i64) -> Option<i64> {
    fn number(rest: &mut &str, most: usize) -> Option<i64> {
        let end = rest.bytes().take(most).take_while(u8::is_ascii_digit).count();
        let (digits, after) = rest.split_at(end);
        *rest = after;
        digits.parse().ok()
    }
    fn word<'a>(rest: &mut &'a str, more: &str) -> &'a str {
        let end = rest.find(|c: char| !c.is_ascii_alphabetic() && !more.contains(c)).unwrap_or(rest.len());
        let (word, after) = rest.split_at(end);
        *rest = after;
        word
    }
    if format.is_empty() || text.is_empty() {
        return None;
    }
    let (mut rest, mut signs) = (text, format.chars());
    // Year, month, day, hour, minute, second.
    let mut all: [Option<i64>; 6] = [None; 6];
    let (mut late, mut offset, mut place, mut exact, mut bare) = (None, None, None, None, false);
    while let Some(sign) = signs.next() {
        match sign {
            'Y' => all[0] = Some(number(&mut rest, 4)?),
            'y' => all[0] = number(&mut rest, 2).map(|y| if y < 70 { 2000 + y } else { 1900 + y }),
            'm' | 'n' => all[1] = Some(number(&mut rest, 2)?),
            'M' | 'F' => {
                let name = word(&mut rest, "").get(..3)?;
                all[1] = Some(time::MONTHS.iter().position(|m| m.eq_ignore_ascii_case(name))? as i64 + 1);
            }
            'd' | 'j' => all[2] = Some(number(&mut rest, 2)?),
            'D' | 'l' | 'S' => _ = word(&mut rest, ""),
            'a' | 'A' => late = Some(word(&mut rest, "").eq_ignore_ascii_case("pm")),
            'g' | 'h' | 'G' | 'H' => all[3] = Some(number(&mut rest, 2)?),
            'i' => all[4] = Some(number(&mut rest, 2)?),
            's' => all[5] = Some(number(&mut rest, 2)?),
            'u' | 'v' => _ = number(&mut rest, 6)?,
            'U' => {
                let minus = rest.strip_prefix('-');
                rest = minus.unwrap_or(rest);
                exact = number(&mut rest, 11).map(|n| if minus.is_some() { -n } else { n });
                exact?;
            }
            'e' | 'T' | 'O' | 'P' | 'p' => {
                let name = word(&mut rest, "/_+-:0123456789");
                let noon = |zone: &str| time::parse(&format!("2000-01-01 12:00:00 {zone}"));
                if name.contains('/') {
                    place = Some(Zone::load(name)?);
                } else if matches!(name, "Z" | "z" | "UTC" | "GMT") {
                    offset = Some(0);
                } else {
                    offset = Some(noon("UTC")? - noon(name)?);
                }
            }
            ' ' => rest = rest.trim_start(),
            '?' => rest = rest.get(rest.chars().next()?.len_utf8()..)?,
            '*' => {
                let end = rest.find(|c: char| c.is_ascii_digit() || " ,;:/.\\()-".contains(c));
                rest = &rest[end.unwrap_or(rest.len())..];
            }
            '+' => rest = "",
            '!' | '|' => bare = true,
            sign => {
                let sign = if sign == '\\' { signs.next()? } else { sign };
                rest = rest.strip_prefix(sign)?;
            }
        }
    }
    if !rest.is_empty() {
        return None;
    }
    if exact.is_some() {
        return exact;
    }
    let zone = place.as_ref().unwrap_or(zone);
    let today = zone.date(now);
    let mut usual = [today.year, today.month as i64, today.day as i64, 0, 0, 0];
    if bare {
        usual = [1970, 1, 1, 0, 0, 0];
    } else if all[3..].iter().all(Option::is_none) {
        usual[3..].copy_from_slice(&[today.hour as i64, today.minute as i64, today.second as i64]);
    }
    let [y, m, d, mut h, i, s] = std::array::from_fn(|n| all[n].unwrap_or(usual[n]));
    if let Some(late) = late {
        h = h % 12 + if late { 12 } else { 0 };
    }
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || h > 24 || i > 59 || s > 60 {
        return None;
    }
    let at = time::day(y, m as u32, d as u32) * 86_400 + h * 3600 + i * 60 + s;
    Some(at - offset.unwrap_or_else(|| zone.at(at - zone.at(at).0 as i64).0 as i64))
}

/// "3 hours ago", "yesterday".
fn ago(text: &str, zone: &Zone, now: i64) -> Option<i64> {
    let text = text.to_ascii_lowercase();
    let today = zone.date(now);
    let midnight = zone.start(today.year, today.month, today.day);
    match &*text {
        "now" => return Some(now),
        "today" => return Some(midnight),
        "yesterday" => return Some(midnight - 86_400),
        _ => {}
    }
    let words: Vec<&str> = text.strip_suffix(" ago")?.split_whitespace().collect();
    let mut back = 0i64;
    for pair in words.chunks(2) {
        let [count, unit] = pair else { return None };
        let length = match unit.trim_end_matches('s') {
            "sec" | "second" => 1,
            "min" | "minute" => 60,
            "hour" => 3600,
            "day" => 86_400,
            "week" => 604_800,
            "month" => 2_629_800,
            "year" => 31_557_600,
            _ => return None,
        };
        back = back.checked_add(count.parse::<u16>().ok()? as i64 * length)?;
    }
    Some(now - back)
}

// ---------------------------------------------------------------- full texts

/// Puts the text from an article's own page in, or takes unwanted parts out,
/// as the feed's settings say.
pub fn full(web: &Web, db: &Mutex<Connection>, feed: &Feed, item: &mut Item, site: &Site) -> Result<()> {
    let commas = [',', ' '];
    let filter = feed.attrs.get("path_entries_filter").text();
    let (path, filter) = (plain(&feed.path), filter.trim_matches(commas));
    let path = path.trim_matches(commas);
    if path.is_empty() && !feed.attrs.get("readable").yes() {
        if !filter.is_empty()
            && let Some(less) = without(&item.content, filter)
        {
            item.attrs.put("original_content", std::mem::replace(&mut item.content, less));
        }
        return Ok(());
    }
    if !wanted(&lock(db), feed, item, site)? {
        return Ok(());
    }
    let text = text(web, feed, &plain(&item.link), path, filter)?;
    let mark = util::hex(&util::random::<16>());
    item.attrs.put("full_content_delimiter", &*mark);
    let text = format!("<!-- FULLCONTENT {mark} start //-->{text}<!-- FULLCONTENT {mark} end //-->");
    match feed.attrs.get("content_action").str() {
        "prepend" => item.content.insert_str(0, &text),
        "append" => item.content.push_str(&text),
        _ => item.attrs.put("original_content", std::mem::replace(&mut item.content, text)),
    }
    Ok(())
}

/// The parts of a web page that a CSS selector names, clean; without one what
/// looks like the text.
pub fn text(web: &Web, feed: &Feed, url: &str, path: &str, filter: &str) -> Result<String> {
    let mut url = url.to_string();
    for _ in 0..4 {
        let reply = web.get(feed, &url, ask::PAGE)?;
        let mut body = reply.text();
        if reply.mime() == "text/plain" {
            body = format!("<pre class=\"text-plain\">{}</pre>", pure::text(&body)).into();
        }
        let dom = dom::parse(&body);
        if let Some(to) = onward(&dom, &reply) {
            url = to;
            continue;
        }
        let base = dom.value(0, "base[href]", "href").trim();
        let base = reply.url.join(base).unwrap_or(reply.url.clone()).to_string();
        if path.is_empty() {
            let Some(html) = readable::extract(&body) else {
                bail!("no text worth calling one is on the page")
            };
            let html = pure(&html, &base);
            return Ok(if filter.is_empty() { None } else { without(&html, filter) }.unwrap_or(html));
        }
        let out: HashSet<u32> =
            if filter.is_empty() { HashSet::new() } else { dom.all(0, filter).into_iter().collect() };
        let mut html = String::new();
        for i in dom.all(0, path).into_iter().filter(|i| !out.contains(i)) {
            // Nested matches could multiply a page without end.
            if html.len() > MOST {
                bail!("the full text is too long");
            }
            pure::outer(&mut html, &dom, i, &out, false);
            html.push('\n');
        }
        let html = pure(&html, &base);
        let html = if filter.is_empty() { None } else { without(&html, filter) }.unwrap_or(html);
        if html.trim().is_empty() {
            bail!("the selector for full texts finds nothing");
        }
        return Ok(html.trim().to_string());
    }
    bail!("the page leads on and on")
}

/// Where a page sends its visitors at once.
fn onward(dom: &Dom, reply: &Reply) -> Option<String> {
    let meta = dom.one(0, "meta[http-equiv=refresh i][content]")?;
    let to =
        dom.attr(meta, "content")?.trim_start_matches(|c: char| c.is_ascii_digit() || ".;, ".contains(c));
    let word = to.get(..3).is_some_and(|w| w.eq_ignore_ascii_case("url"));
    let to = if word { to[3..].trim_start().strip_prefix('=')? } else { to };
    let to = to.trim().trim_matches(['"', '\'']);
    let next = reply.url.join(to).ok()?.to_string();
    (!to.is_empty() && next != reply.url.to_string()).then_some(next)
}

/// Clean HTML without what a selector names, if it names any.
fn without(html: &str, filter: &str) -> Option<String> {
    let mut dom = dom::parse(html);
    let out = dom.all(0, filter);
    let body = dom.find(0, "body").filter(|_| !out.is_empty())?;
    out.into_iter().for_each(|i| dom.detach(i));
    Some(pure::write(&dom, body, ""))
}

/// Whether one of the searches fits for which the feed's owner wants full texts.
fn wanted(db: &Connection, feed: &Feed, item: &Item, site: &Site) -> Result<bool> {
    let searches = feed.attrs.get("path_entries_conditions").items().map(|s| s.text());
    let searches: Vec<String> = searches.filter(|s| !s.trim().is_empty()).collect();
    for search in &searches {
        let mut sql = "SELECT EXISTS(SELECT 1 FROM (SELECT 0 AS id,?1 AS guid,?2 AS title,?3 AS author,?4 AS content,\
            ?5 AS link,?6 AS date,?6 AS lastSeen,0 AS is_read,0 AS is_favorite,?7 AS id_feed,?8 AS tags,\
            NULL AS attributes,NULL AS lastUserModified,NULL AS lastModified) e JOIN feed f ON f.id=e.id_feed WHERE "
            .to_string();
        let texts =
            [&item.id, &item.title, &item.author, &item.content, &item.link].map(|t| Sql::from(t.clone()));
        let mut values = texts.to_vec();
        values.extend([item.date.into(), feed.id.into(), item.tags.clone().into()]);
        view::search(site, search, true)?.sql(&mut sql, &mut values);
        sql.push(')');
        query::refill();
        if db.query_row(&sql, params_from_iter(values), |row| row.get(0))? {
            return Ok(true);
        }
    }
    Ok(searches.is_empty())
}

/// What the feed itself said, without the full text put in.
pub fn without_full(content: &str) -> String {
    let start = content.find("<!-- FULLCONTENT ");
    let end = content.rfind("<!-- FULLCONTENT ").and_then(|at| Some(at + content[at..].find("-->")? + 3));
    match (start, end) {
        (Some(start), Some(end)) if start < end => [&content[..start], &content[end..]].concat(),
        _ => content.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        let zone = Zone::load("Europe/Berlin").unwrap();
        let now = 1_700_000_000; // 14 November 2023, 23:13:20
        for (format, text, want) in [
            ("d.m.Y H:i", "02.07.2024 08:30", Some(1_719_901_800)),
            ("!d/m/y", "02/01/24", Some(1_704_150_000)),
            ("Y-m-d", "2023-11-14", Some(now)),
            ("Y-m-d\\TH:i:s.vP", "2024-01-02T03:04:05.678+02:00", Some(1_704_157_445)),
            ("D, j F Y g:i a T", "Tue, 2 January 2024 3:04 pm UTC", Some(1_704_207_840)),
            ("H:i e", "10:00 America/New_York", Some(1_699_974_000)),
            ("U", "-5", Some(-5)),
            ("Y-m-d", "2023-11-14 x", None),
            ("Y-m-d", "2023-13-14", None),
        ] {
            assert_eq!(moment(format, text, &zone, now), want, "{format} {text}");
        }
        assert_eq!(ago("1 day 2 hours ago", &zone, now), Some(now - 93_600));
        assert_eq!(ago("Yesterday", &zone, now), Some(1_699_830_000));
    }

    #[test]
    fn json_paths() {
        let json = Val::from_json(r#"{"a":{"b":[{"c":"x"},{"c":7}]},"d.e":true,"n":null}"#).unwrap();
        for (path, want) in [
            ("a.b[1].c", "7"),
            ("$", ""),
            ("d.e", "1"),
            ("'t&' & a.b.0.c & \"!\"", "t&x!"),
            ("a.b.9.c", ""),
            ("n.x", ""),
            ("'é'", "é"),
        ] {
            assert_eq!(at(&json, path).text(), want, "{path}");
        }
    }
}
