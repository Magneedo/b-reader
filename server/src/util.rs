//! Small things every part needs: encodings, addresses, hashes, chance.

use std::fmt::Write;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use anyhow::{Context, Result, bail};

// --------------------------------------------------------------- encodings

const PLAIN: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const SAFE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64(data: &[u8], letters: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(letters[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else if pad {
                out.push('=');
            }
        }
    }
    out
}

pub fn b64(data: &[u8]) -> String {
    base64(data, PLAIN, true)
}

/// For addresses and cookies, without padding.
pub fn b64url(data: &[u8]) -> String {
    base64(data, SAFE, false)
}

/// Reads both kinds; white space and padding are optional.
pub fn unb64(text: impl AsRef<[u8]>) -> Option<Vec<u8>> {
    let text = text.as_ref();
    let mut out = Vec::with_capacity(text.len() / 4 * 3 + 2);
    let (mut held, mut bits) = (0u32, 0);
    for c in text {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return None,
        };
        held = held << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((held >> bits) as u8);
        }
    }
    Some(out)
}

pub fn hex(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len() * 2);
    data.iter().for_each(|b| _ = write!(out, "{b:02x}"));
    out
}

pub fn unhex(text: &str) -> Option<Vec<u8>> {
    let digit = |b: u8| (b as char).to_digit(16);
    let pairs = text.as_bytes().chunks(2);
    pairs.map(|p| Some((digit(p[0])? << 4 | digit(*p.get(1)?)?) as u8)).collect()
}

/// Percent-encodes everything but letters, digits and "-_.~".
pub fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => _ = write!(out, "%{b:02X}"),
        }
    }
    out
}

pub fn decode(text: &str) -> String {
    let b = text.as_bytes();
    if !b.contains(&b'%') {
        return text.to_string();
    }
    let digit = |i: usize| b.get(i).and_then(|b| (*b as char).to_digit(16));
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match (b[i], digit(i + 1), digit(i + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high << 4 | low) as u8);
                i += 3;
            }
            (c, ..) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// Reads "a=1&b=2", as in a query or a plain form.
pub fn pairs(text: &str) -> Vec<(String, String)> {
    let part = |t: &str| decode(&t.replace('+', " "));
    let pairs = text.split('&').filter(|p| !p.is_empty());
    pairs
        .map(|p| p.split_once('=').unwrap_or((p, "")))
        .map(|(name, value)| (part(name), part(value)))
        .collect()
}

/// Writes "a=1&b=2".
pub fn query<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let mut out = String::new();
    for (name, value) in pairs {
        if !out.is_empty() {
            out.push('&');
        }
        out.push_str(&encode(name));
        out.push('=');
        out.push_str(&encode(value));
    }
    out
}

/// A parameter of a header value: `boundary` in "multipart/x; boundary=abc".
pub fn param(value: &str, name: &str) -> Option<String> {
    let mut rest = value;
    loop {
        rest = &rest[rest.find(';')? + 1..];
        let (key, after) = rest.split_once('=')?;
        let after = after.trim_start();
        let (text, next) = match after.strip_prefix('"') {
            Some(quoted) => {
                let mut text = String::new();
                let mut chars = quoted.char_indices();
                let mut end = quoted.len();
                while let Some((i, c)) = chars.next() {
                    match c {
                        '"' => {
                            end = i + 1;
                            break;
                        }
                        // Browsers escape quotes as %22 and leave "\" alone.
                        '\\' if quoted[i + 1..].starts_with(['"', '\\']) => {
                            text.extend(chars.next().map(|c| c.1))
                        }
                        c => text.push(c),
                    }
                }
                (text, &quoted[end..])
            }
            None => {
                let end = after.find(';').unwrap_or(after.len());
                (after[..end].trim().to_string(), &after[end..])
            }
        };
        if key.trim().eq_ignore_ascii_case(name) {
            return Some(text);
        }
        rest = next;
    }
}

/// A "Range" header: None to ignore it, Some(None) when nothing of it exists.
#[allow(clippy::type_complexity)]
pub fn range(header: &str, len: u64) -> Option<Option<(u64, u64)>> {
    let (from, to) = header.strip_prefix("bytes=")?.split_once('-')?;
    let to = to.trim();
    if from.trim().is_empty() {
        let last: u64 = to.parse().ok()?;
        return Some((last > 0 && len > 0).then(|| (len.saturating_sub(last), len)));
    }
    let from: u64 = from.trim().parse().ok()?;
    let to = match to {
        "" => len,
        _ => to.parse::<u64>().ok()?.saturating_add(1).min(len),
    };
    Some((from < to).then_some((from, to)))
}

// -------------------------------------------------------------------- text

pub fn position(data: &[u8], what: &[u8]) -> Option<usize> {
    let first = *what.first()?;
    let mut from = 0;
    while let Some(n) = data[from..].iter().position(|b| *b == first) {
        if data[from + n..].starts_with(what) {
            return Some(from + n);
        }
        from += n + 1;
    }
    None
}

/// What stands between two marks.
pub fn between<'a>(text: &'a str, from: &str, to: &str) -> Option<&'a str> {
    let rest = &text[text.find(from)? + from.len()..];
    Some(&rest[..rest.find(to)?])
}

/// White space squeezed to single spaces.
pub fn squeeze(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// The first `most` characters, with "…" when something is missing.
pub fn cut(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((at, _)) => format!("{}…", text[..at].trim_end()),
        None => text.to_string(),
    }
}

/// 1536 → "1.5 KB".
pub fn size(bytes: u64) -> String {
    let mut n = bytes as f64;
    for unit in ["B", "KB", "MB"] {
        if n < 1000.0 {
            let digits = if n < 10.0 && unit != "B" { 1 } else { 0 };
            return format!("{n:.digits$} {unit}");
        }
        n /= 1024.0;
    }
    format!("{n:.1} GB")
}

// ------------------------------------------------------------------- power

/// Root becomes the owner of a part's folder before it touches anything in
/// there: whoever broke into that part may have left links to other places.
pub fn step_down(dir: &Path) -> Result<()> {
    let owner = std::fs::metadata(dir).with_context(|| dir.display().to_string())?;
    let (user, group) = (owner.uid(), owner.gid());
    unsafe {
        if libc::geteuid() != 0 || user == 0 {
            return Ok(());
        }
        let done = libc::setgroups(0, std::ptr::null()) == 0
            && libc::setresgid(group, group, group) == 0
            && libc::setresuid(user, user, user) == 0;
        anyhow::ensure!(done, "cannot become the owner of {}", dir.display());
    }
    Ok(())
}

// ------------------------------------------------------- hashes and chance

pub fn random<const N: usize>() -> [u8; N] {
    let mut out = [0; N];
    let mut at = 0;
    while at < N {
        let n = unsafe { libc::getrandom(out[at..].as_mut_ptr().cast(), N - at, 0) };
        assert!(n > 0, "no random numbers");
        at += n as usize;
    }
    out
}

/// Letters and digits nobody can guess; 22 of them are 128 bits.
pub fn token(letters: usize) -> String {
    let mut out = String::with_capacity(letters);
    while out.len() < letters {
        let byte = random::<1>()[0] & 63;
        if byte < 62 {
            out.push(PLAIN[byte as usize] as char);
        }
    }
    out
}

/// Compares secrets without telling how much of them matched.
pub fn same(a: &str, b: &str) -> bool {
    let differ = a.bytes().zip(b.bytes()).fold(0, |d, (a, b)| d | (a ^ b));
    a.len() == b.len() && differ == 0
}

pub fn sha1(data: &[u8]) -> String {
    hex(ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, data).as_ref())
}

pub fn sha256(data: &[u8]) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, data).as_ref())
}

/// Old interfaces ask for it; never a protection.
pub fn md5(data: &[u8]) -> String {
    const SHIFTS: [[u32; 4]; 4] = [[7, 12, 17, 22], [5, 9, 14, 20], [4, 11, 16, 23], [6, 10, 15, 21]];
    let mut state = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    let mut text = data.to_vec();
    text.push(0x80);
    text.resize(text.len().next_multiple_of(64), 0);
    if data.len() % 64 > 55 {
        text.resize(text.len() + 64, 0);
    }
    let end = text.len() - 8;
    text[end..].copy_from_slice(&(data.len() as u64 * 8).to_le_bytes());
    for block in text.chunks(64) {
        let word = |i: usize| u32::from_le_bytes([0, 1, 2, 3].map(|n| block[i * 4 + n]));
        let [mut a, mut b, mut c, mut d] = state;
        for i in 0..64 {
            let (f, at) = match i / 16 {
                0 => (b & c | !b & d, i),
                1 => (d & b | !d & c, (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), 7 * i % 16),
            };
            let k = (((i + 1) as f64).sin().abs() * 4_294_967_296.0) as u32;
            let sum = a.wrapping_add(f).wrapping_add(k).wrapping_add(word(at));
            (a, d, c) = (d, c, b);
            b = b.wrapping_add(sum.rotate_left(SHIFTS[i / 16][i % 4]));
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d]) {
            *s = s.wrapping_add(v);
        }
    }
    hex(&state.map(u32::to_le_bytes).concat())
}

// --------------------------------------------------------------- addresses

/// An http or https address.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Url {
    pub scheme: String,
    /// In lower case; an IPv6 address keeps its brackets.
    pub host: String,
    pub port: Option<u16>,
    /// Percent-encoded, from the first "/".
    pub path: String,
    pub query: Option<String>,
    pub fragment: Option<String>,
}

impl Url {
    pub fn parse(text: &str) -> Result<Url> {
        let text = text.trim();
        let (scheme, rest) = text.split_once(':').context("no address")?;
        let scheme = scheme.to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            bail!("not a web address");
        }
        let rest = rest.trim_start_matches(['/', '\\']);
        let end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
        let (host, rest) = rest.split_at(end);
        let host = host.rsplit('@').next().unwrap_or("");
        let colon = host.rfind(':').filter(|at| !host[*at..].contains(']'));
        let (host, port) = match colon {
            Some(at) => (&host[..at], Some(&host[at + 1..]).filter(|p| !p.is_empty())),
            None => (host, None),
        };
        let port = port.map(|p| p.parse().context("odd port")).transpose()?;
        let host = ascii(&decode(host).to_lowercase())?;
        let usual = if scheme == "https" { 443 } else { 80 };
        let mut url = Url { scheme, host, port: port.filter(|p| *p != usual), ..Url::default() };
        url.set(rest);
        url.path = steps(&url.path);
        Ok(url)
    }

    /// Reads path, query and fragment.
    fn set(&mut self, rest: &str) {
        let (rest, fragment) = rest.split_once('#').map_or((rest, None), |(r, f)| (r, Some(f)));
        let (path, query) = rest.split_once('?').map_or((rest, None), |(p, q)| (p, Some(q)));
        self.path = tidy(&path.replace('\\', "/"));
        self.query = query.map(tidy);
        self.fragment = fragment.map(tidy);
    }

    /// Where a link on this page leads.
    pub fn join(&self, link: &str) -> Result<Url> {
        let link = link.trim();
        let scheme = link.split_once(':').map(|s| s.0).filter(|s| {
            let mut letters = s.bytes();
            letters.next().is_some_and(|b| b.is_ascii_alphabetic())
                && letters.all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
        });
        if scheme.is_some() {
            return Url::parse(link);
        }
        if link.starts_with("//") {
            return Url::parse(&format!("{}:{link}", self.scheme));
        }
        let mut url = self.clone();
        url.fragment = None;
        match link.as_bytes().first() {
            None => {}
            Some(b'#') => url.fragment = Some(tidy(&link[1..])),
            Some(b'?') => {
                let path = std::mem::take(&mut url.path);
                url.set(link);
                url.path = path;
            }
            Some(b'/') => {
                url.set(link);
                url.path = steps(&url.path);
            }
            Some(_) => {
                let folder = &self.path[..self.path.rfind('/').map_or(0, |at| at + 1)];
                url.set(&format!("{folder}{link}"));
                url.path = steps(&url.path);
            }
        }
        Ok(url)
    }

    /// "example.org:8000", as in a Host header.
    pub fn place(&self) -> String {
        match self.port {
            Some(port) => format!("{}:{port}", self.host),
            None => self.host.clone(),
        }
    }

    pub fn origin(&self) -> String {
        format!("{}://{}", self.scheme, self.place())
    }

    /// Path and query, as in a request.
    pub fn target(&self) -> String {
        match &self.query {
            Some(q) => format!("{}?{q}", self.path),
            None => self.path.clone(),
        }
    }
}

impl std::fmt::Display for Url {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}{}", self.origin(), self.target())?;
        self.fragment.as_ref().map_or(Ok(()), |a| write!(f, "#{a}"))
    }
}

/// Encodes what may not stand in an address and leaves the rest as written.
fn tidy(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        match b {
            b'\r' | b'\n' | b'\t' => {}
            0..=32 | 127.. | b'"' | b'<' | b'>' | b'`' => _ = write!(out, "%{b:02X}"),
            _ => out.push(b as char),
        }
    }
    out
}

/// Resolves "." and "..", as RFC 3986 says.
fn steps(path: &str) -> String {
    let mut out: Vec<&str> = vec![];
    let parts: Vec<&str> = path.split('/').skip(1).collect();
    for (i, part) in parts.iter().enumerate() {
        let last = i + 1 == parts.len();
        match *part {
            "." | "%2e" | "%2E" => {}
            ".." | "%2e%2e" | "%2E%2E" => _ = out.pop(),
            part => {
                out.push(part);
                continue;
            }
        }
        if last {
            out.push("");
        }
    }
    format!("/{}", out.join("/"))
}

/// A host name in the letters DNS knows (RFC 3492 for the others).
fn ascii(host: &str) -> Result<String> {
    // DNS has no longer ones, and working one out takes time.
    let odd = |c: char| match c.is_ascii() {
        true => !c.is_ascii_alphanumeric() && !"-._".contains(c),
        false => c.is_whitespace() || c.is_control(),
    };
    // IPv6 comes in brackets, and nothing else has some.
    let six = host.strip_prefix('[').and_then(|h| h.strip_suffix(']'));
    let fine = match six {
        Some(ip) => ip.parse::<std::net::Ipv6Addr>().is_ok(),
        None => !host.is_empty() && !host.contains(odd),
    };
    if !fine || host.len() > 1000 {
        bail!("odd host name");
    }
    if host.is_ascii() {
        return Ok(host.to_string());
    }
    let labels = host.split(['.', '。']).map(|label| match label.is_ascii() {
        true => label.to_string(),
        false => format!("xn--{}", punycode(label)),
    });
    Ok(labels.collect::<Vec<_>>().join("."))
}

fn punycode(label: &str) -> String {
    let mut out: String = label.chars().filter(char::is_ascii).collect();
    let basic = out.len() as u32;
    if basic > 0 {
        out.push('-');
    }
    let (mut n, mut delta, mut bias, mut done) = (128u32, 0u32, 72u32, basic);
    let total = label.chars().count() as u32;
    while done < total {
        let next = label.chars().map(|c| c as u32).filter(|c| *c >= n).min().unwrap_or(n);
        delta += (next - n) * (done + 1);
        n = next;
        for c in label.chars().map(|c| c as u32) {
            delta += (c < n) as u32;
            if c != n {
                continue;
            }
            let (mut q, mut k) = (delta, 36);
            loop {
                let t = k.max(bias + 1).min(bias + 26) - bias;
                let digit = if q < t { q } else { t + (q - t) % (36 - t) };
                out.push((digit as u8 + if digit < 26 { b'a' } else { b'0' - 26 }) as char);
                if q < t {
                    break;
                }
                q = (q - t) / (36 - t);
                k += 36;
            }
            let mut d = if done == basic { delta / 700 } else { delta / 2 };
            d += d / (done + 1);
            let mut k = 0;
            while d > 455 {
                d /= 35;
                k += 36;
            }
            bias = k + 36 * d / (d + 38);
            delta = 0;
            done += 1;
        }
        delta += 1;
        n += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodings() {
        assert_eq!(b64(b"any carnal pleas"), "YW55IGNhcm5hbCBwbGVhcw==");
        assert_eq!(b64url(&[251, 255]), "-_8");
        for n in 0..70u32 {
            let data: Vec<u8> = (0..n).map(|i| (i * 37) as u8).collect();
            assert_eq!(unb64(b64(&data)).unwrap(), data);
            assert_eq!(unhex(&hex(&data)).unwrap(), data);
        }
        assert_eq!(encode("a b/ü"), "a%20b%2F%C3%BC");
        assert_eq!(decode("a%20b%2F%C3%BC%zz"), "a b/ü%zz");
        assert_eq!(pairs("a=1+2&b&c=%26"), [("a", "1 2"), ("b", ""), ("c", "&")].map(own));
        assert_eq!(md5(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5(&[b'a'; 119]), "8a7bd0732ed6a28ce75f6dabc90e1613");
        assert_eq!(sha1(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(punycode("bücher"), "bcher-kva");
        assert_eq!(punycode("例え"), "r8jz45g");
    }

    fn own((a, b): (&str, &str)) -> (String, String) {
        (a.to_string(), b.to_string())
    }

    #[test]
    fn headers() {
        let value = r#"form-data; name="a\"b"; filename="C:\x;y.txt"; n=1"#;
        assert_eq!(param(value, "name").unwrap(), "a\"b");
        assert_eq!(param(value, "filename").unwrap(), "C:\\x;y.txt");
        assert_eq!(param(value, "n").unwrap(), "1");
        assert_eq!(param(value, "m"), None);
        assert_eq!(range("bytes=0-4", 10), Some(Some((0, 5))));
        assert_eq!(range("bytes=5-", 10), Some(Some((5, 10))));
        assert_eq!(range("bytes=-3", 10), Some(Some((7, 10))));
        assert_eq!(range("bytes=10-", 10), Some(None));
        assert_eq!(range("bytes=0-1,3-4", 10), None);
    }

    #[test]
    fn addresses() {
        let base = Url::parse("HTTP://user@Example.org:80/a/b/c?q=1#x").unwrap();
        assert_eq!(base.to_string(), "http://example.org/a/b/c?q=1#x");
        for (link, to) in [
            ("d", "http://example.org/a/b/d"),
            ("../d?x=ü", "http://example.org/a/d?x=%C3%BC"),
            ("../../../d/", "http://example.org/d/"),
            ("/..", "http://example.org/"),
            ("?y", "http://example.org/a/b/c?y"),
            ("#z", "http://example.org/a/b/c?q=1#z"),
            ("//[::1]:81", "http://[::1]:81/"),
            ("https://Bücher.example", "https://xn--bcher-kva.example/"),
            ("a:b/c", ""),
            ("javascript:x", ""),
        ] {
            let url = base.join(link).map(|u| u.to_string());
            assert_eq!(url.unwrap_or_default(), to, "{link}");
        }
        let long: String = ('\u{4e00}'..'\u{9fff}').collect();
        for host in [
            &*long,
            "a b",
            "ev\til.org",
            "%09x",
            "x.org%0d%0ay%3Az",
            "a\u{85}b",
            "a{b",
            "a:b:80",
            "a%3Fb",
            "a&b",
            "[::1]x",
            "x[::1]",
            "[]",
            "[::x]",
        ] {
            assert!(Url::parse(&format!("https://{host}/")).is_err());
        }
    }
}
