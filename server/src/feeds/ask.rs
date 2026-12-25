//! Asks other servers the way a feed's owner set it up: with login, cookies,
//! headers and proxy, and not before a busy server wants to be asked again.

use std::fs::{self, File};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Result, bail};

use super::Rss;
use super::conf::{Conf, Val};
use super::icons::proxy;
use super::store::Feed;
use crate::client::{Call, Proxy, Reply};
use crate::util::{self, Url};
use crate::{http, time};

/// What the answer should be.
pub const FEED: &str = "application/rss+xml,application/atom+xml,application/rdf+xml,application/xml;q=0.9,\
    text/xml;q=0.9,application/feed+json;q=0.8,text/html;q=0.5,*/*;q=0.1";
pub const PAGE: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";
pub const XML: &str = "application/xml,text/xml;q=0.9,application/xhtml+xml;q=0.8,*/*;q=0.5";
pub const JSON: &str = "application/feed+json,application/json,text/javascript;q=0.8,*/*;q=0.5";
pub const LIST: &str = "text/x-opml,application/xml;q=0.9,text/xml;q=0.9,*/*;q=0.5";
pub const PICTURE: &str = "image/png,image/x-icon,image/svg+xml,image/*;q=0.8,*/*;q=0.1";

/// Nothing that says who runs this.
const AGENT: &str = "Mozilla/5.0 (compatible; FeedReader/1.0)";

pub struct Web {
    data: PathBuf,
    system: Arc<Conf>,
    /// Places in our own network that feeds may come from.
    inside: Vec<String>,
}

impl Web {
    pub fn new(app: &Rss) -> Result<Web> {
        let system = app.system()?;
        let inside = system.get("internal_host_allowlist").items().map(|p| p.str().to_string()).collect();
        Ok(Web { data: app.data.clone(), system, inside })
    }

    /// Sends a request for a feed. Any status counts as an answer.
    pub fn ask(&self, feed: &Feed, url: &str, accept: &str, more: Vec<(&str, String)>) -> Result<Reply> {
        let wait = self.wait(feed, url);
        if wait > 0 {
            bail!("the server wants to be left alone until {}", time::iso(wait));
        }
        let own = feed.attrs.get("curl_params");
        let option = |number: &str| match own.get(number) {
            Val::Null => self.system.get("curl_options").get(number),
            own => own,
        };
        let mut call = Call::get(Url::parse(url)?);
        call.inside = &self.inside;
        call.blind = !feed.attrs.get("ssl_verify").bool().unwrap_or(true);
        call.follow = option("52").bool().unwrap_or(true);
        call.jar = !option("10031").is_null();
        call.hops = match option("68").int() {
            Some(n) if n >= 0 => n.min(20) as usize,
            Some(_) => 20,
            None => 4,
        };
        let seconds = |from: &Val| from.get("timeout").int().filter(|s| *s > 0);
        let wait = seconds(&feed.attrs).or(seconds(self.system.get("limits"))).unwrap_or(20);
        call.wait = Duration::from_secs(wait.min(600) as u64);
        call.proxy = way(&proxy(feed, &self.system), option("101").int().unwrap_or(0));
        // What the owner set counts more than what is usual.
        let mut head: Vec<(&str, String)> = vec![];
        for line in option("10023").items() {
            let Some((name, value)) = line.str().split_once(':') else { continue };
            let name = name.trim();
            if own_header(name) {
                let known = ["Accept", "Authorization", "Content-Type", "Cookie", "User-Agent"];
                let name = known.into_iter().find(|k| k.eq_ignore_ascii_case(name)).unwrap_or(name);
                head.push((name, value.trim().to_string()));
            }
        }
        if option("47").yes() {
            call.method = "POST";
            call.body = option("10015").text().into_bytes();
            head.push(("Content-Type", "application/x-www-form-urlencoded".into()));
        }
        let login = if feed.auth.is_empty() { login(url) } else { feed.auth.clone() };
        if !login.is_empty() {
            head.push(("Authorization", format!("Basic {}", util::b64(login.as_bytes()))));
        }
        head.extend(more);
        let agent = Some(option("10018").text()).filter(|a| !a.is_empty()).unwrap_or(AGENT.into());
        for (name, value) in
            [("Cookie", option("10022").text()), ("User-Agent", agent), ("Accept", accept.into())]
        {
            if !value.is_empty() {
                head.push((name, value));
            }
        }
        for (name, value) in head {
            if !call.head.iter().any(|h| h.0.eq_ignore_ascii_case(name)) && !value.contains(['\r', '\n']) {
                call.head.push((name, value));
            }
        }
        let reply = call.send()?;
        if matches!(reply.status, 429 | 503) {
            self.set_wait(feed, url, reply.header("retry-after").unwrap_or(""));
        }
        Ok(reply)
    }

    /// Asks for something that has to be there.
    pub fn get(&self, feed: &Feed, url: &str, accept: &str) -> Result<Reply> {
        let reply = self.ask(feed, url, accept, vec![])?;
        if !matches!(reply.status, 200..=299) {
            bail!("{}", said(reply.status));
        }
        Ok(reply)
    }

    /// The moment until which a server wants no more requests, or 0. The old
    /// app keeps it as the date of a file.
    pub fn wait(&self, feed: &Feed, url: &str) -> i64 {
        let Some(path) = self.wait_file(feed, url) else { return 0 };
        let until = super::conf::stamp(&path).0;
        if until > time::now() {
            return until;
        }
        if until > 0 {
            let _ = fs::remove_file(path);
        }
        0
    }

    fn set_wait(&self, feed: &Feed, url: &str, told: &str) {
        let Some(path) = self.wait_file(feed, url) else { return };
        let limit = |name: &str| self.system.get("limits").get(name).int().unwrap_or(0);
        let now = time::now();
        let until = match told.trim().parse::<u32>() {
            Ok(seconds) => now + seconds as i64,
            Err(_) => time::parse(told).unwrap_or(now + limit("retry_after_default").max(600)),
        };
        let until = until.clamp(now, now + limit("retry_after_max").max(3600));
        let _ = fs::create_dir_all(self.data.join("Retry-After"));
        let when = UNIX_EPOCH + Duration::from_secs(until.max(0) as u64);
        if let Ok(file) = File::create(path) {
            let _ = file.set_modified(when);
        }
    }

    fn wait_file(&self, feed: &Feed, url: &str) -> Option<PathBuf> {
        let place = Url::parse(url).ok()?;
        let mut name = util::encode(&place.place());
        if inner(&place.host) {
            name += &format!("_{}", util::sha256(url.as_bytes()));
        }
        let proxy = proxy(feed, &self.system);
        if !proxy.is_empty() {
            name += &format!("_{}", util::encode(&proxy));
        }
        (name.len() < 250).then(|| self.data.join("Retry-After").join(format!("{name}.txt")))
    }
}

/// A status in words.
pub fn said(status: u16) -> String {
    format!("HTTP {status} {}", http::reason(status))
}

/// Whether a header may be set by hand. The others belong to the connection,
/// or would sign somebody in here.
fn own_header(name: &str) -> bool {
    let bare: String =
        name.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
    let fixed = [
        "",
        "host",
        "connection",
        "contentlength",
        "transferencoding",
        "acceptencoding",
        "remoteuser",
        "xwebauthuser",
    ];
    !fixed.contains(&&*bare) && name.bytes().all(|b| b.is_ascii_graphic())
}

/// A server that is not out in the world, by its name.
fn inner(host: &str) -> bool {
    let ends = ["internal", "intranet", "lan", "local", "localdomain", "localhost"];
    match host.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
        Ok(ip) => !crate::client::public(ip),
        Err(_) => host.rsplit_once('.').is_none_or(|h| ends.contains(&h.1)),
    }
}

/// "user:password" out of an address, or "".
pub fn login(url: &str) -> String {
    let rest = url.split_once("://").map_or("", |u| u.1);
    let place = rest.split(['/', '?', '#']).next().unwrap_or("");
    place.rsplit_once('@').map_or(String::new(), |p| util::decode(p.0))
}

/// A proxy the way curl reads it: "[user:password@]host[:port]".
fn way(text: &str, kind: i64) -> Option<Proxy> {
    if text.is_empty() || text.contains('/') {
        return None;
    }
    let (login, place) = text.rsplit_once('@').unwrap_or(("", text));
    let (host, port) = match place.rsplit_once(':').filter(|p| !p.1.contains(']')) {
        Some((host, port)) => (host, port.parse().unwrap_or(1080)),
        None => (place, 1080),
    };
    Some(Proxy { kind, host: host.to_string(), port, login: util::decode(login) })
}

/// An address as somebody typed it, if it is one: stays as it is, but gets
/// "https://" and letters that everybody can read.
pub fn address(text: &str) -> Option<String> {
    let text = text.trim();
    let web = super::store::web(text);
    let text = if web { text.to_string() } else { format!("https://{}", text.trim_start_matches('/')) };
    let odd = |c: char| c.is_whitespace() || c.is_control() || "<>\"`{}|\\^".contains(c);
    let url = Url::parse(&text).ok().filter(|u| !u.host.is_empty() && !text.contains(odd))?;
    Some(if text.is_ascii() { text } else { url.to_string() })
}
