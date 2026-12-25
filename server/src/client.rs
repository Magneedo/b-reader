//! Requests to other servers: HTTP/1.1 with TLS, kept-alive connections and a
//! deadline for the whole exchange.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, RootCertStore, SignatureScheme, StreamOwned,
};

use crate::text;
use crate::util::{self, Url};

const ROOTS: &str = "/etc/ssl/certs/ca-certificates.crt";
/// How long an unused connection stays open.
const IDLE: Duration = Duration::from_secs(50);
const HOPS: usize = 8;

pub struct Call<'a> {
    pub method: &'a str,
    pub url: Url,
    pub head: Vec<(&'a str, String)>,
    pub body: Vec<u8>,
    /// For the whole exchange, redirects included.
    pub wait: Duration,
    /// Bytes of the unpacked answer.
    pub limit: usize,
    /// Whether to go where a redirect points, and how often.
    pub follow: bool,
    pub hops: usize,
    /// Brings cookies back that were set on the way.
    pub jar: bool,
    /// Takes any certificate.
    pub blind: bool,
    /// Places inside this network that may be asked all the same: "name",
    /// "name:80", "10.0.0.0/8" or "*".
    pub inside: &'a [String],
    pub proxy: Option<Proxy>,
}

/// A server that passes requests on.
#[derive(Clone)]
pub struct Proxy {
    /// As curl counts them: 0 HTTP, 2 HTTPS, 4 to 7 SOCKS.
    pub kind: i64,
    pub host: String,
    pub port: u16,
    /// "name:password"
    pub login: String,
}

pub struct Reply {
    pub status: u16,
    /// Names in lower case.
    pub head: Vec<(String, String)>,
    /// Where the answer came from after redirects.
    pub url: Url,
    /// Where the address asked for has moved for good.
    pub moved: Option<Url>,
    pub body: Vec<u8>,
}

impl<'a> Call<'a> {
    pub fn get(url: Url) -> Call<'a> {
        Call {
            method: "GET",
            url,
            head: vec![],
            body: vec![],
            wait: Duration::from_secs(20),
            limit: 16 << 20,
            follow: true,
            hops: HOPS,
            jar: false,
            blind: false,
            inside: &[],
            proxy: None,
        }
    }

    pub fn with(mut self, name: &'a str, value: impl Into<String>) -> Call<'a> {
        self.head.push((name, value.into()));
        self
    }

    pub fn wait(mut self, seconds: f32) -> Call<'a> {
        self.wait = Duration::from_secs_f32(seconds);
        self
    }

    /// Sends the request. Any status counts as an answer.
    pub fn send(mut self) -> Result<Reply> {
        let until = Instant::now() + self.wait;
        let (mut moved, mut good) = (None, true);
        for _ in 0..=self.hops {
            let mut reply = self.once(until)?;
            if self.jar {
                self.remember(&reply);
            }
            let to = reply.header("location").filter(|_| self.follow);
            let Some(to) = to.filter(|_| matches!(reply.status, 301 | 302 | 303 | 307 | 308)) else {
                reply.moved = moved;
                return Ok(reply);
            };
            let to = self.url.join(to)?;
            good &= matches!(reply.status, 301 | 308);
            if good {
                moved = Some(to.clone());
            }
            if matches!(reply.status, 301..=303) && self.method != "HEAD" {
                self.method = "GET";
                self.body.clear();
                self.head.retain(|h| h.0 != "Content-Type");
            }
            // Another port is another server, and without TLS anybody can listen.
            let port = |u: &Url| u.port.unwrap_or(if u.scheme == "https" { 443 } else { 80 });
            let upgrade =
                (&*self.url.scheme, port(&self.url), &*to.scheme, port(&to)) == ("http", 80, "https", 443);
            if to.host != self.url.host || to.origin() != self.url.origin() && !upgrade {
                self.head.retain(|h| !matches!(h.0, "Authorization" | "Cookie"));
            }
            self.url = to;
        }
        bail!("too many redirects")
    }

    fn remember(&mut self, reply: &Reply) {
        let old = self.head.iter().position(|h| h.0 == "Cookie").map(|at| self.head.swap_remove(at).1);
        let (old, new) = (old.unwrap_or_default(), reply.cookies());
        let name = |pair: &str| pair.split('=').next().unwrap_or("").trim().to_string();
        let kept = old.split("; ").filter(|o| !o.is_empty() && !new.split("; ").any(|n| name(n) == name(o)));
        let all: Vec<&str> = kept.chain(new.split("; ").filter(|n| !n.is_empty())).collect();
        if !all.is_empty() {
            self.head.push(("Cookie", all.join("; ")));
        }
    }

    fn once(&self, until: Instant) -> Result<Reply> {
        // Whom a connection leads to, and how; only the same may use it again.
        let proxy = self.proxy.as_ref().map(|p| (&p.host, p.port, p.kind, &p.login));
        let place = format!("{:?}", (self.url.origin(), proxy, self.blind, self.inside));
        // Without TLS a proxy reads the request itself.
        let mut target = self.url.target();
        let mut login = String::new();
        if let Some(proxy) = self.proxy.as_ref().filter(|p| p.kind < 4 && self.url.scheme == "http") {
            target = format!("{}{target}", self.url.origin());
            login = proxy.header();
        }
        let mut request = format!("{} {target} HTTP/1.1\r\n{login}", self.method);
        request += &format!("Host: {}\r\n", self.url.place());
        for (name, value) in &self.head {
            if value.contains(['\r', '\n']) {
                bail!("odd header");
            }
            request += &format!("{name}: {value}\r\n");
        }
        if !self.head.iter().any(|h| h.0 == "Accept-Encoding") {
            request += "Accept-Encoding: gzip, deflate\r\n";
        }
        if !self.body.is_empty() || self.method == "POST" {
            request += &format!("Content-Length: {}\r\n", self.body.len());
        }
        request += "\r\n";
        let mut request = request.into_bytes();
        request.extend_from_slice(&self.body);
        // A kept connection may have been closed by the other side meanwhile,
        // or hold the rest of an answer that was longer than it said.
        while let Some(mut line) = Line::kept(&place, until) {
            match line.write(&request).and_then(|_| line.line()) {
                Ok(first) if first.starts_with("HTTP/") => return self.answer(line, first, place),
                Err(e) if e.kind() == io::ErrorKind::TimedOut => return Err(e.into()),
                _ => {}
            }
        }
        let mut line = Line::open(self, until)?;
        line.write(&request)?;
        let first = line.line()?;
        self.answer(line, first, place)
    }

    fn answer(&self, mut line: Line, mut first: String, place: String) -> Result<Reply> {
        let mut reply = Reply { status: 0, head: vec![], url: self.url.clone(), moved: None, body: vec![] };
        loop {
            let status = first.strip_prefix("HTTP/1.").and_then(|l| l.get(2..5));
            reply.status = status.and_then(|s| s.parse().ok()).context("no HTTP answer")?;
            loop {
                let line = line.line()?;
                let Some((name, value)) = line.split_once(':') else {
                    break;
                };
                let (name, value) = (name.to_ascii_lowercase(), value.trim().to_string());
                reply.head.push((name, value));
                if reply.head.len() > 200 {
                    bail!("too many headers");
                }
            }
            if !(100..200).contains(&reply.status) {
                break;
            }
            reply.head.clear();
            first = line.line()?;
        }
        let bare = self.method == "HEAD" || matches!(reply.status, 204 | 304);
        let chunked = reply.header("transfer-encoding").is_some_and(|t| t.contains("chunked"));
        let length = reply.header("content-length").and_then(|n| n.parse::<usize>().ok());
        let mut keep = !reply.header("connection").is_some_and(|c| c.eq_ignore_ascii_case("close"));
        let mut body = vec![];
        let much = || anyhow::anyhow!("the answer is too large");
        if bare {
        } else if chunked {
            loop {
                let size = line.line()?;
                let size = size.split(';').next().unwrap_or("").trim();
                let size = usize::from_str_radix(size, 16).context("odd chunk")?;
                if size == 0 {
                    while !line.line()?.is_empty() {}
                    break;
                }
                if size > self.limit - body.len() {
                    return Err(much());
                }
                line.body(size, &mut body)?;
                line.line()?;
            }
        } else if let Some(n) = length {
            if n > self.limit {
                return Err(much());
            }
            line.body(n, &mut body)?;
        } else {
            keep = false;
            let most = self.limit as u64 + 1;
            let end = (&mut line.from).take(most).read_to_end(&mut body);
            // Many servers close a TLS connection without saying goodbye.
            if let Err(e) = end
                && e.kind() != io::ErrorKind::UnexpectedEof
            {
                return Err(e.into());
            }
            if body.len() > self.limit {
                return Err(much());
            }
        }
        if keep {
            line.keep(place);
        }
        let packed = reply.header("content-encoding").unwrap_or("").to_ascii_lowercase();
        reply.body = match packed.as_str() {
            _ if body.is_empty() => body,
            "" | "identity" => body,
            "gzip" | "x-gzip" => unpack(gzip(&body).context("damaged answer")?, false, self.limit)?,
            "deflate" => {
                let zlib = body[0] & 15 == 8
                    && body.len() > 1
                    && (body[0] as u32 * 256 + body[1] as u32).is_multiple_of(31);
                unpack(&body, zlib, self.limit)?
            }
            _ => bail!("unknown compression"),
        };
        Ok(reply)
    }
}

fn unpack(data: &[u8], zlib: bool, limit: usize) -> Result<Vec<u8>> {
    use miniz_oxide::inflate;
    let out = match zlib {
        true => inflate::decompress_to_vec_zlib_with_limit(data, limit),
        false => inflate::decompress_to_vec_with_limit(data, limit),
    };
    out.map_err(|e| anyhow::anyhow!("damaged answer: {e}"))
}

/// The deflate stream inside a gzip file.
fn gzip(b: &[u8]) -> Option<&[u8]> {
    let flags = *b.get(3).filter(|_| b.starts_with(&[31, 139, 8]))?;
    let mut at = 10;
    if flags & 4 != 0 {
        at += 2 + u16::from_le_bytes([*b.get(at)?, *b.get(at + 1)?]) as usize;
    }
    for flag in [8, 16] {
        if flags & flag != 0 {
            at += b.get(at..)?.iter().position(|b| *b == 0)? + 1;
        }
    }
    if flags & 2 != 0 {
        at += 2;
    }
    b.get(at..)
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.head.iter().find(|h| h.0 == name).map(|h| &*h.1)
    }

    /// The type without parameters, in lower case.
    pub fn mime(&self) -> String {
        let kind = self.header("content-type").unwrap_or("");
        kind.split(';').next().unwrap_or("").trim().to_ascii_lowercase()
    }

    pub fn ok(self) -> Result<Reply> {
        if !(200..300).contains(&self.status) {
            bail!("answered {}", self.status);
        }
        Ok(self)
    }

    /// The body as text, in whatever letters the server used.
    pub fn text(&self) -> String {
        let kind = self.header("content-type").unwrap_or("");
        text::decode(&self.body, util::param(kind, "charset").as_deref())
    }

    pub fn json(&self) -> Result<serde_json::Value> {
        serde_json::from_slice(&self.body).context("not JSON")
    }

    /// Cookies the server set, ready to send back.
    pub fn cookies(&self) -> String {
        let set = self.head.iter().filter(|h| h.0 == "set-cookie");
        let pairs = set.filter_map(|h| h.1.split(';').next());
        pairs.collect::<Vec<_>>().join("; ")
    }
}

// ------------------------------------------------------------- connections

/// A socket that gives up at a moment instead of after a pause.
struct Timed {
    socket: TcpStream,
    until: Instant,
}

impl Timed {
    fn left(&self) -> io::Result<Option<Duration>> {
        let left = self.until.saturating_duration_since(Instant::now());
        match left.is_zero() {
            true => Err(io::Error::new(io::ErrorKind::TimedOut, "took too long")),
            false => Ok(Some(left)),
        }
    }
}

impl Read for Timed {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.socket.set_read_timeout(self.left()?)?;
        let slow = |e: io::Error| match e.kind() {
            io::ErrorKind::WouldBlock => io::Error::new(io::ErrorKind::TimedOut, "took too long"),
            _ => e,
        };
        self.socket.read(b).map_err(slow)
    }
}

impl Write for Timed {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.socket.set_write_timeout(self.left()?)?;
        self.socket.write(b)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

enum Wire {
    Plain(Timed),
    Tls(Box<StreamOwned<ClientConnection, Wire>>),
}

impl Wire {
    fn last(&mut self, until: Instant) {
        match self {
            Wire::Plain(w) => w.until = until,
            Wire::Tls(w) => w.sock.last(until),
        }
    }

    fn secure(self, host: &str, blind: bool) -> Result<Wire> {
        let name = ServerName::try_from(host.to_string())?;
        let connection = ClientConnection::new(config(blind)?, name)?;
        Ok(Wire::Tls(Box::new(StreamOwned::new(connection, self))))
    }
}

impl Write for Wire {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match self {
            Wire::Plain(w) => w.write(b),
            Wire::Tls(w) => w.write(b),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Wire::Plain(w) => w.flush(),
            Wire::Tls(w) => w.flush(),
        }
    }
}

impl Read for Wire {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        match self {
            Wire::Plain(w) => w.read(b),
            Wire::Tls(w) => w.read(b),
        }
    }
}

struct Line {
    from: BufReader<Wire>,
}

/// Unused connections: whereto, since when.
static KEPT: Mutex<Vec<(String, Instant, Line)>> = Mutex::new(vec![]);

impl Line {
    fn kept(place: &str, until: Instant) -> Option<Line> {
        let mut kept = KEPT.lock().unwrap();
        kept.retain(|k| k.1.elapsed() < IDLE);
        let at = kept.iter().rposition(|k| k.0 == place)?;
        let mut line = kept.swap_remove(at).2;
        line.from.get_mut().last(until);
        Some(line)
    }

    fn keep(self, place: String) {
        let mut kept = KEPT.lock().unwrap();
        kept.retain(|k| k.1.elapsed() < IDLE);
        if kept.len() < 64 && self.from.buffer().is_empty() {
            kept.push((place, Instant::now(), self));
        }
    }

    fn open(call: &Call, until: Instant) -> Result<Line> {
        let tls = call.url.scheme == "https";
        let port = call.url.port.unwrap_or(if tls { 443 } else { 80 });
        let host = call.url.host.trim_matches(['[', ']']);
        let mut wire = match &call.proxy {
            Some(proxy) => proxy.open(host, port, tls, call, until)?,
            None => Wire::Plain(connect(host, port, call.inside, until)?),
        };
        if tls {
            wire = wire.secure(host, call.blind)?;
        }
        Ok(Line { from: BufReader::with_capacity(16 << 10, wire) })
    }

    fn write(&mut self, b: &[u8]) -> io::Result<()> {
        let to = self.from.get_mut();
        to.write_all(b).and_then(|_| to.flush())
    }

    /// That many bytes more. What the other side announces costs nothing
    /// before it comes.
    fn body(&mut self, size: usize, to: &mut Vec<u8>) -> io::Result<()> {
        match (&mut self.from).take(size as u64).read_to_end(to)? == size {
            true => Ok(()),
            false => Err(io::ErrorKind::UnexpectedEof.into()),
        }
    }

    fn line(&mut self) -> io::Result<String> {
        let mut line = vec![];
        (&mut self.from).take(64 << 10).read_until(b'\n', &mut line)?;
        if line.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(String::from_utf8_lossy(&line).trim_end_matches(['\r', '\n']).to_string())
    }
}

fn connect(host: &str, port: u16, inside: &[String], until: Instant) -> Result<Timed> {
    let mut found: Vec<_> = (host, port).to_socket_addrs().context("unknown host")?.collect();
    if std::env::var_os("LOCAL_NETWORK").is_none() {
        found.retain(|a| public(a.ip()) || allowed(inside, host, port, a.ip()));
    }
    found.sort_by_key(|a| a.is_ipv6());
    let mut socket = Err(anyhow::anyhow!("not a public address"));
    for address in found {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            bail!("took too long");
        }
        let most = left.min(Duration::from_secs(5));
        socket = TcpStream::connect_timeout(&address, most).context("cannot connect");
        if socket.is_ok() {
            break;
        }
    }
    let socket = socket?;
    socket.set_nodelay(true)?;
    Ok(Timed { socket, until })
}

impl Proxy {
    fn header(&self) -> String {
        match &*self.login {
            "" => String::new(),
            login => format!("Proxy-Authorization: Basic {}\r\n", util::b64(login.as_bytes())),
        }
    }

    /// A line to `host` that leads through this server. It looks the name up.
    fn open(&self, host: &str, port: u16, tls: bool, call: &Call, until: Instant) -> Result<Wire> {
        let ours = |ip: IpAddr| !public(ip) && !allowed(call.inside, host, port, ip);
        let hidden = match host.parse() {
            Ok(ip) => ours(ip),
            Err(_) if homely(host) => !allowed(call.inside, host, port, IpAddr::from([0; 4])),
            // These two want that nobody else hears the name.
            Err(_) if matches!(self.kind, 6 | 7) => false,
            Err(_) => (host, port).to_socket_addrs().is_ok_and(|mut all| all.any(|a| ours(a.ip()))),
        };
        if hidden && std::env::var_os("LOCAL_NETWORK").is_none() {
            bail!("not a public address");
        }
        let mut wire = Wire::Plain(connect(&self.host, self.port, call.inside, until)?);
        let refused = || anyhow::anyhow!("the proxy refused");
        let short = |text: &str| u8::try_from(text.len()).context("too long for the proxy");
        match self.kind {
            4 | 6 => {
                let mut ask = vec![4, 1];
                ask.extend(port.to_be_bytes());
                ask.extend([0, 0, 0, 1]);
                ask.extend([self.login.split(':').next().unwrap_or("").as_bytes(), &[0]].concat());
                ask.extend([host.as_bytes(), &[0]].concat());
                wire.write_all(&ask)?;
                let mut answer = [0; 8];
                wire.read_exact(&mut answer)?;
                if answer[1] != 90 {
                    return Err(refused());
                }
            }
            5 | 7 => {
                wire.write_all(if self.login.is_empty() { &[5, 1, 0] } else { &[5, 2, 0, 2] })?;
                let mut answer = [0; 2];
                wire.read_exact(&mut answer)?;
                if answer[1] == 2 {
                    let (name, word) = self.login.split_once(':').unwrap_or((&self.login, ""));
                    let ask =
                        [&[1, short(name)?], name.as_bytes(), &[short(word)?], word.as_bytes()].concat();
                    wire.write_all(&ask)?;
                    wire.read_exact(&mut answer)?;
                }
                if answer[1] != 0 {
                    return Err(refused());
                }
                wire.write_all(
                    &[&[5, 1, 0, 3, short(host)?], host.as_bytes(), &port.to_be_bytes()].concat(),
                )?;
                let mut answer = [0; 5];
                wire.read_exact(&mut answer)?;
                if answer[1] != 0 {
                    return Err(refused());
                }
                let rest = match answer[3] {
                    1 => 5,
                    4 => 17,
                    _ => answer[4] as usize + 2,
                };
                wire.read_exact(&mut vec![0; rest])?;
            }
            kind => {
                if kind == 2 {
                    wire = wire.secure(&self.host, call.blind)?;
                }
                if tls {
                    let place = if host.contains(':') {
                        format!("[{host}]:{port}")
                    } else {
                        format!("{host}:{port}")
                    };
                    let login = self.header();
                    write!(wire, "CONNECT {place} HTTP/1.1\r\nHost: {place}\r\n{login}\r\n")?;
                    wire.flush()?;
                    let mut head = vec![];
                    while !head.ends_with(b"\r\n\r\n") {
                        let mut byte = [0];
                        wire.read_exact(&mut byte)?;
                        head.push(byte[0]);
                        if head.len() > 16 << 10 {
                            return Err(refused());
                        }
                    }
                    if head.get(9..12) != Some(b"200") {
                        return Err(refused());
                    }
                }
            }
        }
        Ok(wire)
    }
}

/// Names that only mean something inside a network, and numbers that are no
/// address to us but may be one to whoever reads them more generously.
fn homely(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let last = host.rsplit('.').next().unwrap_or("");
    !host.contains('.')
        || last.starts_with(|c: char| c.is_ascii_digit())
        || matches!(last, "localhost" | "local" | "internal" | "intranet" | "lan" | "home" | "corp" | "arpa")
}

/// Whether the owner allowed a place inside this network.
fn allowed(inside: &[String], host: &str, port: u16, ip: IpAddr) -> bool {
    let bits = |ip: IpAddr| match ip {
        IpAddr::V4(ip) => (u32::from(ip) as u128, 32),
        IpAddr::V6(ip) => (u128::from(ip), 128),
    };
    inside.iter().any(|one| {
        let one = one.trim();
        if let Some((net, length)) = one.split_once('/') {
            let (Ok(net), Ok(length)) = (net.parse::<IpAddr>(), length.parse::<u32>()) else { return false };
            let ((net, size), (ip, own)) = (bits(net), bits(ip.to_canonical()));
            return size == own && length <= size && (net ^ ip).checked_shr(size - length).unwrap_or(0) == 0;
        }
        let name = one.strip_suffix(&format!(":{port}")).unwrap_or(one).trim_matches(['[', ']']);
        one == "*" || name.eq_ignore_ascii_case(host) || name.parse() == Ok(ip)
    })
}

/// Feeds and pictures may name any address; those inside this server or its
/// networks are none of their business.
pub fn public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            !(ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_multicast()
                || ip.is_broadcast()
                || ip.is_documentation()
                || a == 0
                || a >= 240
                || a == 100 && b & 0xc0 == 64
                || a == 198 && b & 0xfe == 18)
        }
        // Only 2000::/3 is in use on the internet; 6to4 and NAT64 wrap others.
        IpAddr::V6(ip) => ip.segments()[0] & 0xe000 == 0x2000 && ip.segments()[0] != 0x2002,
    }
}

fn config(blind: bool) -> Result<Arc<ClientConfig>> {
    static CONFIG: [OnceLock<Arc<ClientConfig>>; 2] = [OnceLock::new(), OnceLock::new()];
    let held = &CONFIG[blind as usize];
    if let Some(config) = held.get() {
        return Ok(config.clone());
    }
    let pem = std::fs::read_to_string(ROOTS).context(ROOTS)?;
    let mut roots = RootCertStore::empty();
    let certificates = pem.split("-----BEGIN CERTIFICATE-----").skip(1).filter_map(|c| {
        let der = util::unb64(c.split("-----").next()?)?;
        Some(CertificateDer::from(der))
    });
    roots.add_parsable_certificates(certificates);
    let provider = Arc::new(provider());
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    if blind {
        config.dangerous().set_certificate_verifier(Arc::new(Blind));
    }
    Ok(held.get_or_init(|| Arc::new(config)).clone())
}

/// Takes every certificate, for servers whose owners know no better.
#[derive(Debug)]
struct Blind;

impl ServerCertVerifier for Blind {
    fn verify_server_cert(
        &self,
        _: &CertificateDer,
        _: &[CertificateDer],
        _: &ServerName,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        provider().signature_verification_algorithms.supported_schemes()
    }
}

/// The one of ring; the other is several times as large.
#[allow(deprecated)]
fn provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inside() {
        let list = ["rss-bridge:80", "127.0.0.1:8080", "10.0.0.0/8", "fd00::/8", "box"].map(String::from);
        let may = |host: &str, port, ip: &str| allowed(&list, host, port, ip.parse().unwrap());
        assert!(may("rss-bridge", 80, "172.17.0.2") && !may("rss-bridge", 81, "172.17.0.2"));
        assert!(may("x", 8080, "127.0.0.1") && !may("x", 80, "127.0.0.1"));
        assert!(may("x", 1, "10.200.0.1") && !may("x", 1, "11.0.0.1") && !may("x", 1, "::1"));
        assert!(may("x", 1, "fd12::1") && may("Box", 443, "192.168.0.1"));
        assert!(!allowed(&[], "x", 80, "127.0.0.1".parse().unwrap()));
        assert!(allowed(&["*".into()], "x", 80, "::1".parse().unwrap()));
        assert!(allowed(&["0.0.0.0/0".into()], "x", 80, "127.0.0.1".parse().unwrap()));
        for host in ["localhost", "nas", "x.LAN", "a.localhost.", "127.1", "0x7f.0x1", "2130706433"] {
            assert!(homely(host), "{host}");
        }
        assert!(!["example.org", "a.b.example.org.", "x.onion"].iter().any(|h| homely(h)));
    }
}
