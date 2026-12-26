//! Web addresses: links as seen from the page they are on.

use std::net::IpAddr;

/// The parts of an http or https address. `path` may be empty.
struct Parts<'a> {
    https: bool,
    /// Name and password with the '@' after them.
    user: &'a str,
    host: &'a str,
    port: &'a str,
    path: &'a str,
    /// With its '?'.
    query: &'a str,
    /// With its '#'.
    fragment: &'a str,
}

fn split(text: &str, at: impl Fn(char) -> bool) -> (&str, &str) {
    text.split_at(text.find(at).unwrap_or(text.len()))
}

fn parts(url: &str) -> Option<Parts<'_>> {
    let (scheme, rest) = url.split_once("://")?;
    let https = scheme.eq_ignore_ascii_case("https");
    if !https && !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let (authority, rest) = split(rest, |c| matches!(c, '/' | '?' | '#'));
    let (user, server) = authority.split_at(authority.rfind('@').map_or(0, |i| i + 1));
    let bracket = server.rfind(']').unwrap_or(0);
    let colon = server[bracket..].find(':').map(|i| i + bracket);
    let (host, port) = server.split_at(colon.unwrap_or(server.len()));
    // Others may read a backslash differently, and so another host.
    let odd = |c: char| c == '\\' || c.is_whitespace() || c.is_control();
    if host.is_empty() || authority.contains(odd) {
        return None;
    }
    let (path, rest) = split(rest, |c| matches!(c, '?' | '#'));
    let (query, fragment) = split(rest, |c| c == '#');
    Some(Parts {
        https,
        user,
        host,
        port: port.trim_start_matches(':'),
        path,
        query,
        fragment,
    })
}

/// Scheme, host and port: what a sign-in is good for.
pub fn origin(url: &str) -> Option<(bool, String, u16)> {
    let p = parts(url)?;
    let usual = if p.https { 443 } else { 80 };
    let port = match p.port {
        "" => usual,
        port => port.parse().ok()?,
    };
    Some((p.https, p.host.to_lowercase(), port))
}

/// Whom to connect to for an address, and what to ask there: origin, host as
/// it is written, path and query, with nothing in them that would end a line.
#[cfg(feature = "kobo")]
pub fn target(url: &str) -> Option<((bool, String, u16), &str, String)> {
    let p = parts(url)?;
    let mut ask = String::from(if p.path.is_empty() { "/" } else { "" });
    escape(&mut ask, p.path, "");
    escape(&mut ask, p.query, "");
    let server = url.split_once("://")?.1;
    let server = split(server, |c| matches!(c, '/' | '?' | '#')).0;
    let written = &server[p.user.len()..];
    Some((origin(url)?, written, ask))
}

/// Whether the internet does not lead to a host: this machine, a home, a VPN.
pub fn is_near(host: &str) -> bool {
    const ENDS: [&str; 6] = [
        ".localhost",
        ".local",
        ".lan",
        ".internal",
        ".home.arpa",
        ".ts.net",
    ];
    match host.trim_matches(['[', ']']).parse() {
        Ok(IpAddr::V4(ip)) => {
            let [a, b, ..] = ip.octets();
            ip.is_loopback() || ip.is_private() || ip.is_link_local() || a == 100 && b & 0xc0 == 64
        }
        Ok(IpAddr::V6(ip)) => {
            ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local()
        }
        Err(_) => {
            let number = host.starts_with(|c: char| c.is_ascii_digit());
            !host.contains('.') && !number || ENDS.iter().any(|end| host.ends_with(end))
        }
    }
}

pub fn host(url: &str) -> Option<String> {
    Some(origin(url)?.1)
}

/// Escapes what must not stand in an address as it is.
fn escape(out: &mut String, text: &str, also: &str) {
    for b in text.bytes() {
        match b {
            0..=0x20 | b'"' | b'<' | b'>' | 0x7f.. => out.push_str(&format!("%{b:02X}")),
            _ if also.contains(b as char) => out.push_str(&format!("%{b:02X}")),
            _ => out.push(b as char),
        }
    }
}

/// `path` without its "." and ".." steps.
fn straight(path: &str) -> String {
    let mut steps: Vec<&str> = vec![];
    let mut all = path.trim_start_matches('/').split('/').peekable();
    // Slashes at the start, but for the first, are empty steps.
    let empty = path.len() - path.trim_start_matches('/').len();
    steps.resize(empty.saturating_sub(1), "");
    while let Some(step) = all.next() {
        let last = all.peek().is_none();
        match step.to_ascii_lowercase().replace("%2e", ".").as_str() {
            "." => {}
            ".." => drop(steps.pop()),
            _ => {
                steps.push(step);
                continue;
            }
        }
        if last {
            steps.push("");
        }
    }
    format!("/{}", steps.join("/"))
}

/// `href` as seen from the page at `base`.
pub fn join(base: &str, href: &str) -> Option<String> {
    let href: String = href.trim().replace(['\t', '\n', '\r'], "");
    let scheme = split(&href, |c| !c.is_ascii_alphanumeric() && !"+-.".contains(c));
    let web = |s: &str| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https");
    if scheme.1.starts_with(':') && scheme.0.starts_with(|c: char| c.is_ascii_alphabetic()) {
        if !web(scheme.0) {
            return Some(href);
        }
        // "https:/host" and the like are meant as "https://host".
        let rest = scheme.1[1..].trim_start_matches(['/', '\\']);
        return Some(clean(parts(&format!("{}://{}", scheme.0, slashes(rest)))?));
    }
    let b = parts(base)?;
    let href = slashes(&href);
    if let Some(rest) = href.strip_prefix("//") {
        let scheme = if b.https { "https" } else { "http" };
        let rest = rest.trim_start_matches('/');
        return Some(clean(parts(&format!("{scheme}://{rest}"))?));
    }
    let (path, rest) = split(&href, |c| matches!(c, '?' | '#'));
    let (query, fragment) = split(rest, |c| c == '#');
    let folder = b.path.rfind('/').map_or("/", |i| &b.path[..=i]);
    let whole = match path {
        "" => b.path.to_string(),
        path if path.starts_with('/') => path.to_string(),
        path => format!("{folder}{path}"),
    };
    let same = path.is_empty() && query.is_empty();
    Some(clean(Parts {
        path: &whole,
        query: if same { b.query } else { query },
        fragment,
        ..b
    }))
}

/// Backslashes before the query are slashes on the web.
fn slashes(href: &str) -> String {
    let (path, rest) = split(href, |c| matches!(c, '?' | '#'));
    path.replace('\\', "/") + rest
}

fn clean(p: Parts) -> String {
    let mut out = String::from(if p.https { "https://" } else { "http://" });
    out.push_str(p.user);
    out.push_str(&p.host.to_lowercase());
    if !p.port.is_empty() && p.port != if p.https { "443" } else { "80" } {
        out.push(':');
        out.push_str(p.port);
    }
    escape(&mut out, &straight(p.path), "`{}^");
    escape(&mut out, p.query, "'");
    escape(&mut out, p.fragment, "`");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_joined() {
        let base = "https://Example.org:443/a/b/c.html?x=1#top";
        for (href, whole) in [
            ("d.png", "https://example.org/a/b/d.png"),
            ("../d e.png", "https://example.org/a/d%20e.png"),
            ("../../../d/./", "https://example.org/d/"),
            ("/", "https://example.org/"),
            ("?y=2", "https://example.org/a/b/c.html?y=2"),
            ("#end", "https://example.org/a/b/c.html?x=1#end"),
            ("", "https://example.org/a/b/c.html?x=1"),
            ("//cdn.net", "https://cdn.net/"),
            ("HTTP://A.b:80/é", "http://a.b/%C3%A9"),
            ("\\d\\e", "https://example.org/d/e"),
            ("mailto:a@b.c", "mailto:a@b.c"),
        ] {
            assert_eq!(join(base, href).as_deref(), Some(whole), "{href}");
        }
        assert_eq!(join("no address", "a"), None);
    }

    #[cfg(feature = "kobo")]
    #[test]
    fn an_address_is_one_line() {
        let ask = |url| target(url).unwrap().2;
        assert_eq!(ask("https://a.b"), "/");
        assert_eq!(ask("https://a.b?x=1#y"), "/?x=1");
        assert_eq!(
            ask("https://a.b/c%20d/é e?q=\"1 2\""),
            "/c%20d/%C3%A9%20e?q=%221%202%22"
        );
        assert_eq!(
            ask("http://a.b/c HTTP/1.1\r\nX: y\r\n\r\n"),
            "/c%20HTTP/1.1%0D%0AX:%20y%0D%0A%0D%0A"
        );
        assert!(target("http://a.b\r\nX: y/").is_none());
    }

    #[test]
    fn a_sign_in_stays_with_its_server() {
        let own = origin("https://books.org");
        assert_eq!(origin("HTTPS://Books.org:443/x"), own);
        for other in [
            "http://books.org/",
            "https://books.org:8443/",
            "https://books.org@evil.net/",
            "https://books.org\\@evil.net/",
            "https://evil.net/books.org",
        ] {
            assert_ne!(origin(other), own, "{other}");
        }
    }
}
