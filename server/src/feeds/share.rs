//! Lists of articles and feeds for other programs: RSS, JSON and OPML.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Result, bail};
use rusqlite::Connection;

use super::conf::Val;
use super::greader::{guarded, item};
use super::query::Query;
use super::store::{self, Category, Entry, Feed, Of};
use super::view::{self, View};
use super::{Args, Rss, Site, User, is_name, plain};
use crate::http::{Req, Res, Status, reason};
use crate::{add, time, util};

/// Articles that are read from the database and sent in one go.
const BATCH: usize = 50;

/// Feeds by number, with the names of their categories.
pub type Shelf = HashMap<i64, (Feed, String)>;

pub fn shelf(db: &Connection) -> Result<Shelf> {
    let all = store::tree(db)?.into_iter();
    Ok(all.flat_map(|c| c.feeds.into_iter().map(move |f| (f.id, (f, c.name.clone())))).collect())
}

/// Sends articles in batches: nothing waits for a slow visitor, and nothing big
/// is ever in memory. `each` writes one and learns whether it is the first.
pub fn stream(
    user: Arc<User>,
    mime: &'static str,
    ids: Vec<i64>,
    head: String,
    tail: String,
    each: impl Fn(&mut String, bool, &Entry, &Feed, &str) + Send + 'static,
) -> Result<Res> {
    let shelf = shelf(&user.db())?;
    let write = move |to: &mut dyn std::io::Write| {
        let (mut out, mut first) = (head, true);
        for ids in ids.chunks(BATCH) {
            let entries = store::entries(&user.db(), ids, "content").map_err(std::io::Error::other)?;
            for entry in &entries {
                if let Some((feed, category)) = shelf.get(&entry.feed) {
                    each(&mut out, first, entry, feed, category);
                    first = false;
                }
            }
            to.write_all(out.as_bytes())?;
            out.clear();
        }
        out.push_str(&tail);
        to.write_all(out.as_bytes())
    };
    Ok(Res::stream(mime, Box::new(write)))
}

/// A stored text for XML, which allows fewer letters than HTML.
fn xml(stored: &str) -> String {
    super::escape(&plain(stored)).replace(|c: char| !fit(c), "\u{fffd}")
}

fn fit(c: char) -> bool {
    !matches!(c, '\0'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{fffe}' | '\u{ffff}')
}

/// How a list presents itself.
#[derive(Default)]
pub struct Front {
    /// All of them as they are stored, addresses as they are.
    pub title: String,
    pub about: String,
    pub image: String,
    pub page: String,
    pub own: String,
    /// Labels as categories, with something before their names.
    pub labels: Option<String>,
    pub no_tags: bool,
}

pub fn rss(site: &Site, view: &View, front: Front) -> Result<Res> {
    let ids = view.ids(&site.user.db())?;
    let zone = site.zone.clone();
    let date = move |at: i64| time::mail(at, zone.at(at).0);
    let (title, page, now) = (xml(&front.title), super::escape(&front.page), time::now());
    let about = if front.about.is_empty() { format!("Articles of {title}") } else { xml(&front.about) };
    let mut head = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<rss version=\"2.0\" xmlns:atom=\"http://www.w3.org/2005/Atom\" \
         xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:media=\"http://search.yahoo.com/mrss/\">\n<channel>\n\
         <title>{title}</title>\n<link>{page}</link>\n<description>{about}</description>\n<pubDate>{}</pubDate>\n\
         <lastBuildDate>{}</lastBuildDate>\n\
         <atom:link href=\"{}\" rel=\"self\" type=\"application/rss+xml\"/>\n",
        date(now),
        time::http(now),
        super::escape(&front.own)
    );
    if !front.image.is_empty() {
        let image = xml(&front.image);
        add!(head, "<image><url>{image}</url><title>{title}</title><link>{page}</link></image>\n");
    }
    let each = move |out: &mut String, _: bool, e: &Entry, _: &Feed, _: &str| {
        add!(out, "<item>\n<title>{}</title>\n<link>{}</link>\n", xml(&e.title()), xml(e.link()));
        for name in e.authors() {
            add!(out, "<dc:creator>{}</dc:creator>\n", xml(&name));
        }
        if let Some(before) = &front.labels {
            for name in e.labels.items() {
                add!(out, "<category>{}{}</category>\n", xml(before), xml(name.str()));
            }
        }
        for tag in e.tags().into_iter().filter(|_| !front.no_tags) {
            add!(out, "<category>{}</category>\n", xml(tag));
        }
        media(out, e);
        out.push_str("<description><![CDATA[");
        out.push_str(&e.content.replace("]]>", "]]]]><![CDATA[>").replace(|c: char| !fit(c), "\u{fffd}"));
        let date = date(e.date);
        add!(
            out,
            "]]></description>\n<pubDate>{date}</pubDate>\n<guid isPermaLink=\"false\">{}</guid>\n</item>\n",
            e.id
        );
    };
    stream(
        site.user.clone(),
        "application/rss+xml; charset=utf-8",
        ids,
        head,
        "</channel>\n</rss>\n".into(),
        each,
    )
}

/// Pictures, sound and films that belong to an article.
fn media(out: &mut String, e: &Entry) {
    let attribute = |out: &mut String, from: &Val, name: &str| {
        if from.get(name).yes() {
            add!(out, " {name}=\"{}\"", xml(&from.get(name).text()));
        }
    };
    let mut all: Vec<Val> = e.attrs.get("enclosures").items().cloned().collect();
    let thumb = e.attrs.get("thumbnail");
    if thumb.get("url").yes() {
        out.push_str("<media:thumbnail");
        ["url", "width", "height", "time"].iter().for_each(|name| attribute(out, thumb, name));
        out.push_str("/>\n");
        let mut thumb = thumb.clone();
        if thumb.get("medium").is_null() {
            thumb.put("medium", "image");
        }
        all.insert(0, thumb);
    }
    for (i, one) in all.iter().enumerate() {
        let url = one.get("url").str();
        if url.is_empty() || all[..i].iter().any(|m| m.get("url").str() == url) {
            continue;
        }
        out.push_str("<media:content");
        ["url", "medium", "type", "length", "height", "width"]
            .iter()
            .for_each(|name| attribute(out, one, name));
        out.push('>');
        if one.get("title").yes() {
            add!(out, "<media:title type=\"html\">{}</media:title>", xml(&one.get("title").text()));
        }
        let credit = one.get("credit");
        for name in credit.items().chain([credit]).map(Val::str).filter(|n| !n.is_empty()) {
            add!(out, "<media:credit>{}</media:credit>", xml(name));
        }
        out.push_str("</media:content>\n");
        // Programs that load torrents only look here.
        let file = url.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
        let kind = "application/x-bittorrent";
        if file.starts_with("magnet:") || file.ends_with(".torrent") || one.get("type").str() == kind {
            add!(out, "<enclosure url=\"{}\" type=\"{kind}\"", xml(url));
            attribute(out, one, "length");
            out.push_str("/>\n");
        }
    }
}

/// Articles as another reader can import them. `kind` says where they are from:
/// "starred", "feed/4" or "query/token".
pub fn json(user: Arc<User>, ids: Vec<i64>, kind: &str, title: &str, labels: bool) -> Result<Res> {
    let id = format!("user/{}/state/org.freshrss/{kind}", user.name);
    let head =
        Val::from([("id", id.into()), ("title", title.into()), ("author", (&*user.name).into())]).json();
    let head = format!("{},\"items\":[\n", &head[..head.len() - 1]);
    let each = move |out: &mut String, first: bool, e: &Entry, feed: &Feed, category: &str| {
        out.push_str(if first { "" } else { ",\n" });
        if labels || e.labels.is_null() {
            item(out, e, feed, category, true);
        } else {
            let mut bare = e.clone();
            bare.labels = Val::Null;
            item(out, &bare, feed, category, true);
        }
    };
    stream(user, "application/json; charset=utf-8", ids, head, "\n]}\n".into(), each)
}

// -------------------------------------------------------------------- OPML

/// The names of feed kinds in OPML files.
pub const KINDS: [(i64, &str); 6] = [
    (0, "rss"),
    (10, "HTML+XPath"),
    (15, "XML+XPath"),
    (25, "JSONFeed"),
    (30, "JSON+DotNotation"),
    (35, "HTML+XPath+JSON+DotNotation"),
];
pub const PRIORITIES: [(i64, &str); 5] = [
    (store::IMPORTANT, "important"),
    (store::MAIN, "main"),
    (store::CATEGORY, "category"),
    (store::ALONE, "feed"),
    (store::HIDDEN, "hidden"),
];
/// Where scraping settings are kept, and which ones go into files.
pub const FIELDS: [&str; 10] = [
    "item",
    "itemTitle",
    "itemContent",
    "itemUri",
    "itemAuthor",
    "itemTimestamp",
    "itemTimeFormat",
    "itemThumbnail",
    "itemCategories",
    "itemUid",
];
/// Fetch options that go into private files: curl's names and numbers.
pub const CURL: [(&str, &str); 10] = [
    ("COOKIE", "10022"),
    ("COOKIEFILE", "10031"),
    ("FOLLOWLOCATION", "52"),
    ("MAXREDIRS", "68"),
    ("POST", "47"),
    ("POSTFIELDS", "10015"),
    ("PROXY", "10004"),
    ("PROXYTYPE", "101"),
    ("USERAGENT", "10018"),
    ("HTTPHEADER", "10023"),
];

/// Searches that make an action happen, one per line.
pub fn filters(attrs: &Val, action: &str) -> String {
    let all = attrs.get("filters").items();
    let some = all.filter(|f| f.get("actions").items().any(|a| a.str() == action));
    some.map(|f| f.get("search").str()).collect::<Vec<_>>().join("\n")
}

fn outline(out: &mut String, feed: &Feed, private: bool) {
    let name = |list: &[(i64, &'static str)], n: i64| list.iter().find(|p| p.0 == n).map_or("", |p| p.1);
    let kind = Some(name(&KINDS, feed.kind)).filter(|k| !k.is_empty()).unwrap_or("rss");
    let get = |name: &str| feed.attrs.get(name).str().to_string();
    let address = |stored: &str| if private { plain(stored) } else { super::public(&plain(stored)) };
    let mut all: Vec<(String, String)> = vec![
        ("text".into(), plain(feed.title())),
        ("type".into(), kind.into()),
        ("xmlUrl".into(), address(&feed.url)),
        ("htmlUrl".into(), address(&feed.site)),
        ("description".into(), plain(&feed.about)),
    ];
    let mut own = |name: &str, value: String| all.push((format!("frss:{name}"), value));
    if feed.priority != store::MAIN {
        own("priority", name(&PRIORITIES, feed.priority).into());
    }
    let criterion = get("unicityCriteria");
    own("unicityCriteria", if criterion == "id" { String::new() } else { criterion });
    if feed.attrs.get("unicityCriteriaForced").bool() == Some(true) {
        own("unicityCriteriaForced", "true".into());
    }
    if feed.ttl != 0 {
        own("ttl", feed.ttl.to_string());
    }
    let (source, start) =
        if matches!(feed.kind, 30 | 35) { ("json_dotnotation", "json") } else { ("xpath", "xPath") };
    if matches!(feed.kind, 10 | 15 | 30 | 35) {
        for field in FIELDS {
            let value = feed.attrs.get(source).get(field).text();
            own(&format!("{start}{}{}", field[..1].to_uppercase(), &field[1..]), value);
        }
    }
    if feed.kind == 35 {
        own("xPathToJson", get("xPathToJson"));
    }
    own("filtersActionRead", filters(&feed.attrs, "read"));
    own("cssFullContent", plain(&feed.path));
    let conditions: Vec<&str> = feed.attrs.get("path_entries_conditions").items().map(Val::str).collect();
    own("cssFullContentConditions", conditions.join("\n").trim().into());
    own("cssContentFilter", get("path_entries_filter"));
    for (name, number) in CURL.iter().filter(|_| private) {
        let value = feed.attrs.get("curl_params").get(number);
        let lines: Vec<&str> = value.items().map(Val::str).collect();
        let text = match value {
            Val::Bool(b) => b.to_string(),
            Val::Map(_) => lines.join("\n"),
            value => value.text(),
        };
        own(&format!("CURLOPT_{name}"), text);
    }
    out.push_str("<outline");
    for (name, value) in all.iter().filter(|a| !a.1.is_empty()) {
        // Line breaks in an attribute turn into spaces unless they are written like this.
        add!(out, " {name}=\"{}\"", xml(&super::escape(value)).replace('\n', "&#10;"));
    }
    out.push_str("/>\n");
}

/// A list of feeds that other readers can import. Muted ones can stay out, and
/// how to fetch them, keys in addresses too, is only for the owner.
pub fn opml(title: &str, tree: &[Category], alone: Option<&Feed>, muted: bool, private: bool) -> String {
    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<opml xmlns:frss=\"https://freshrss.org/opml\" version=\"2.0\">\n\
         <head>\n<title>{}</title>\n<dateCreated>{}</dateCreated>\n</head>\n<body>\n",
        xml(title),
        time::mail(time::now(), 0)
    );
    for category in tree {
        add!(out, "<outline text=\"{}\"", xml(&category.name));
        if category.kind == 2 && private {
            add!(out, " frss:opmlUrl=\"{}\"", xml(&super::escape(category.attrs.get("opml_url").str())));
        }
        out.push_str(">\n");
        category.feeds.iter().filter(|f| muted || f.ttl >= 0).for_each(|f| outline(&mut out, f, private));
        out.push_str("</outline>\n");
    }
    alone.into_iter().for_each(|f| outline(&mut out, f, private));
    out.push_str("</body>\n</opml>\n");
    out
}

/// The feeds of a view, for `?a=opml` and shared searches.
pub fn feeds(site: &Site, of: Of, tree: Vec<Category>) -> Result<Res> {
    let title = site.system.get("title").str();
    let list = match of {
        Of::Main | Of::All | Of::Every => opml(title, &tree, None, false, false),
        Of::Category(id) => {
            let one: Vec<Category> = tree.into_iter().filter(|c| c.id == id).collect();
            opml(title, &one, None, false, false)
        }
        Of::Feed(id) => opml(title, &[], view::find(&tree, id).map(|f| f.1), true, false),
        _ => bail!(Status(404)),
    };
    Ok(Res::xml("application/xml; charset=utf-8", list))
}

// --------------------------------------------------------- shared searches

/// A saved search that its owner shares: /api/query.php?user=…&t=…&f=rss
pub fn query(app: &Rss, req: &mut Req) -> Result<Res> {
    let refused = |status: u16, text: &str| {
        let text = if text.is_empty() { format!("{}!", reason(status)) } else { text.to_string() };
        Ok(guarded(Res::text(text).code(status)))
    };
    let args = Args(req.args());
    let (token, format, name) = (args.get("t"), args.get("f"), args.get("user"));
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return refused(422, "The address needs a token: t=…");
    }
    if !["atom", "greader", "html", "json", "opml", "rss"].contains(&format) {
        return refused(422, "The address needs a format: f=rss, html, json, greader or opml");
    }
    if !is_name(name) {
        return refused(422, "The address needs a user: user=…");
    }
    if !app.system()?.get("api_enabled").yes() {
        return refused(503, "");
    }
    if req.path != "/api/query.php" {
        return refused(400, "");
    }
    let Some(user) = app.user(name)?.filter(|u| u.conf().is_ok_and(|c| c.get("enabled").yes())) else {
        return refused(404, "");
    };
    let site = app.site(user)?;
    let shared = if matches!(format, "atom" | "rss" | "html") { "shareRss" } else { "shareOpml" };
    let fits = |q: &&Val| util::same(q.get("token").str(), token) && q.get(shared).yes();
    let Some(saved) = site.conf.get("queries").items().find(fits).cloned() else {
        return refused(404, "");
    };
    let mut wanted = args.clone();
    for name in ["get", "search"] {
        wanted.set(name, saved.get(name).str());
    }
    for name in ["order", "sort"] {
        if args.get(name).is_empty() {
            wanted.set(name, saved.get(name).str());
        }
    }
    wanted.set("cid", "");
    let mut state = saved.get("state").int().unwrap_or(0);
    if state & (store::READ | store::UNREAD) == 0 {
        state |= store::READ | store::UNREAD;
    }
    wanted.set("state", &state.to_string());
    let (tree, labels) = {
        let db = site.user.db();
        (store::tree(&db)?, store::labels(&db)?)
    };
    let mut view = View::of(&site, &wanted, &tree, &labels)?;
    let more = view::search(&site, args.get("search"), false)?;
    // Twice not is yes; but so it cannot name a hidden feed to see it here.
    let more = Query::Not(Box::new(Query::Not(Box::new(more))));
    view.query = Query::All(vec![view.query, more]);
    let title = saved.get("name").str().to_string();
    let base = format!("{}/api/query.php?user={name}&t={token}", req.origin());
    let res = match format {
        "opml" => guarded(feeds(&site, view.of, tree)?),
        "json" | "greader" => {
            let ids = view.ids(&site.user.db())?;
            guarded(json(site.user.clone(), ids, &format!("query/{token}"), &plain(&title), false)?)
        }
        "html" => {
            let about = saved.get("description").str();
            guarded(super::edit::shared(&site, &view, &title, about, &format!("{base}&f=rss"))?)
        }
        _ => guarded(rss(
            &site,
            &view,
            Front {
                title,
                about: saved.get("description").str().into(),
                image: saved.get("imageUrl").str().into(),
                page: format!("{base}&f=html"),
                own: format!("{base}&f=rss"),
                labels: saved
                    .get("includeUserLabels")
                    .yes()
                    .then(|| saved.get("userLabelPrefix").str().into()),
                no_tags: saved.get("excludeArticleTags").yes(),
            },
        )?),
    };
    Ok(res
        .with("Access-Control-Allow-Methods", "GET")
        .with("Access-Control-Allow-Origin", "*")
        .with("Access-Control-Max-Age", "600")
        .with("Cache-Control", "public, max-age=60"))
}
