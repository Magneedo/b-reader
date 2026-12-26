//! A small HTTP/1.1 server that sits behind nginx: one thread per kept-alive
//! connection, on a socket handed over by systemd or one it opens itself.

use std::borrow::Cow;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixListener;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::{html, time, util};

const HEAD_LIMIT: u64 = 64 << 10;
const CONNECTIONS: usize = 256;
/// What one form may hold: files, and bytes of everything that is none.
const FILES: usize = 100;
const FIELDS: usize = 8 << 20;
/// How long a kept-alive connection may stay silent.
const SILENCE: Duration = Duration::from_secs(75);

/// An error with an HTTP status: `bail!(Status(404))`.
#[derive(Debug)]
pub struct Status(pub u16);

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} {}", self.0, reason(self.0))
    }
}
impl std::error::Error for Status {}

pub fn reason(status: u16) -> &'static str {
    match status {
        101 => "Switching Protocols",
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        410 => "Gone",
        413 => "Content Too Large",
        422 => "Unprocessable Content",
        416 => "Range Not Satisfiable",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

// ---------------------------------------------------------------- requests

pub struct Req<'c> {
    pub method: String,
    /// Without the query, percent-decoded.
    pub path: String,
    /// The same as sent, for the few to whom "+" and "%2B" differ.
    pub raw: String,
    /// As sent, without the "?".
    pub query: String,
    /// Names in lower case.
    pub head: Vec<(String, String)>,
    body: Body<'c>,
}

struct Body<'c> {
    from: &'c mut BufReader<TcpStream>,
    left: u64,
    chunked: bool,
}

/// What a form sent: its plain fields and its files.
#[derive(Default)]
pub struct Form {
    pub fields: Vec<(String, String)>,
    pub files: Vec<Upload>,
}

pub struct Upload {
    pub field: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
    /// A nameless temporary file, at its start.
    pub file: File,
}

impl Form {
    pub fn get(&self, name: &str) -> &str {
        find(&self.fields, name).unwrap_or("")
    }

    pub fn has(&self, name: &str) -> bool {
        find(&self.fields, name).is_some()
    }

    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        let same = move |f: &&(String, String)| f.0 == name;
        self.fields.iter().filter(same).map(|f| &*f.1)
    }
}

fn find<'a>(pairs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    pairs.iter().find(|p| p.0 == name).map(|p| &*p.1)
}

impl<'c> Req<'c> {
    /// None when the other side closed the connection between requests.
    fn read(from: &'c mut BufReader<TcpStream>) -> io::Result<Option<Req<'c>>> {
        let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_string());
        let mut line = Vec::with_capacity(256);
        let mut left = HEAD_LIMIT;
        let mut next = |line: &mut Vec<u8>, from: &mut BufReader<TcpStream>| {
            line.clear();
            let n = from.take(left).read_until(b'\n', line)?;
            left -= n as u64;
            if n > 0 && line.last() != Some(&b'\n') {
                return Err(bad("header too long"));
            }
            while matches!(line.last(), Some(b'\r' | b'\n')) {
                line.pop();
            }
            Ok(n)
        };
        if next(&mut line, from)? == 0 {
            return Ok(None);
        }
        let first = String::from_utf8_lossy(&line).into_owned();
        let mut words = first.split(' ');
        let (Some(method), Some(target), Some(_)) = (words.next(), words.next(), words.next()) else {
            return Err(bad("no request line"));
        };
        // Absolute targets keep only their path.
        let target = match target.split_once("://") {
            Some((_, rest)) if !target.starts_with('/') => rest.find('/').map_or("/", |at| &rest[at..]),
            _ => target,
        };
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let mut head = Vec::with_capacity(24);
        loop {
            if next(&mut line, from)? == 0 {
                return Err(bad("headers cut short"));
            }
            if line.is_empty() {
                break;
            }
            let text = String::from_utf8_lossy(&line);
            let (name, value) = text.split_once(':').ok_or_else(|| bad("no header name"))?;
            if name.contains(|c: char| c.is_whitespace()) {
                return Err(bad("odd header name"));
            }
            head.push((name.to_ascii_lowercase(), value.trim().to_string()));
        }
        // Two answers to where the body ends could hide a second request.
        let mut ends = head.iter().filter(|h| matches!(&*h.0, "transfer-encoding" | "content-length"));
        let (chunked, left) = match (ends.next(), ends.next()) {
            (None, _) => (false, 0),
            (Some((name, how)), None)
                if name == "transfer-encoding" && how.eq_ignore_ascii_case("chunked") =>
            {
                (true, 0)
            }
            (Some((name, n)), None) if name == "content-length" && n.bytes().all(|b| b.is_ascii_digit()) => {
                (false, n.parse().map_err(|_| bad("odd length"))?)
            }
            _ => return Err(bad("odd length")),
        };
        if find(&head, "expect").is_some() {
            from.get_ref().write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        }
        Ok(Some(Req {
            method: method.to_string(),
            path: util::decode(path),
            raw: path.to_string(),
            query: query.to_string(),
            head,
            body: Body { from, left, chunked },
        }))
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        find(&self.head, name)
    }

    pub fn cookie(&self, name: &str) -> Option<&str> {
        let all = self.head.iter().filter(|h| h.0 == "cookie");
        all.flat_map(|h| h.1.split(';')).find_map(|c| {
            let (n, v) = c.trim().split_once('=')?;
            (n == name).then_some(v)
        })
    }

    /// The first query parameter of that name.
    pub fn arg(&self, name: &str) -> Option<String> {
        let mut args = util::pairs(&self.query).into_iter();
        args.find(|p| p.0 == name).map(|p| p.1)
    }

    pub fn args(&self) -> Vec<(String, String)> {
        util::pairs(&self.query)
    }

    /// The path's parts, without empty ones.
    pub fn parts(&self) -> Vec<String> {
        let parts = self.path.split('/').filter(|p| !p.is_empty());
        parts.map(str::to_string).collect()
    }

    pub fn is_post(&self) -> bool {
        self.method == "POST"
    }

    /// The visitor's address as nginx reports it.
    pub fn from(&self) -> IpAddr {
        let ip = self.header("x-real-ip").and_then(|ip| ip.parse().ok());
        ip.unwrap_or(Ipv4Addr::LOCALHOST.into())
    }

    /// "https://books.example.org", for addresses that must be complete.
    pub fn origin(&self) -> String {
        let scheme = self.header("x-forwarded-proto").unwrap_or("http");
        format!("{scheme}://{}", self.header("host").unwrap_or("localhost"))
    }

    /// Whether a page of this very site sent the request. Anything that acts on
    /// a cookie's authority must check it.
    pub fn own(&self) -> bool {
        if let Some(site) = self.header("sec-fetch-site") {
            return matches!(site, "same-origin" | "none");
        }
        match self.header("origin") {
            Some(o) => o.split_once("://").map(|o| o.1) == self.header("host"),
            None => true,
        }
    }

    /// The whole body, or 413.
    pub fn body(&mut self, limit: u64) -> Result<Vec<u8>> {
        if self.body.left > limit {
            bail!(Status(413));
        }
        // What a visitor announces costs nothing before it comes.
        let mut out = Vec::with_capacity(self.body.left.min(64 << 10) as usize);
        (&mut self.body).take(limit + 1).read_to_end(&mut out)?;
        if out.len() as u64 > limit {
            bail!(Status(413));
        }
        Ok(out)
    }

    pub fn json(&mut self) -> Result<Value> {
        let body = self.body(8 << 20)?;
        serde_json::from_slice(&body).map_err(|_| Status(400).into())
    }

    pub fn reader(&mut self) -> &mut dyn Read {
        &mut self.body
    }

    /// Fields and files of a submitted form. Files go to nameless temporary
    /// files in `dir`, and without one none are taken; `limit` is for everything
    /// together.
    pub fn form(&mut self, limit: u64, dir: Option<&Path>) -> Result<Form> {
        let kind = self.header("content-type").unwrap_or("").to_string();
        let Some(mark) = util::param(&kind, "boundary") else {
            let body = self.body(limit.min(FIELDS as u64))?;
            // Each costs more than the letters it has.
            if body.iter().filter(|b| **b == b'&').count() > FIELDS / 100 {
                bail!(Status(413));
            }
            return Ok(Form { fields: util::pairs(&String::from_utf8_lossy(&body)), files: vec![] });
        };
        if self.body.left > limit {
            bail!(Status(413));
        }
        // No browser's is longer than the standard allows (RFC 2046).
        if mark.is_empty() || mark.len() > 70 {
            bail!(Status(400));
        }
        let mark = format!("\r\n--{mark}");
        let body = (&mut self.body).take(limit);
        let mut from = Parts {
            // The first mark has no line break before it.
            held: b"\r\n".to_vec(),
            at: 0,
            from: body,
            mark: mark.as_bytes(),
        };
        let mut form = Form::default();
        let (mut files, mut room) = (0, FIELDS);
        from.part(&mut io::sink())?;
        while from.another()? {
            let (mut field, mut name, mut mime) = (String::new(), None, String::new());
            loop {
                let line = String::from_utf8_lossy(&from.line()?).into_owned();
                let Some((head, value)) = line.split_once(':') else {
                    break;
                };
                if head.eq_ignore_ascii_case("content-disposition") {
                    field = util::param(value, "name").unwrap_or_default();
                    name = util::param(value, "filename");
                } else if head.eq_ignore_ascii_case("content-type") {
                    mime = value.trim().to_string();
                }
            }
            if let Some(name) = name {
                let dir = dir.ok_or(Status(400))?;
                files += 1;
                if files > FILES {
                    bail!(Status(413));
                }
                let mut file = temporary(dir)?;
                let size = from.part(&mut file)?;
                file.seek(SeekFrom::Start(0))?;
                if size > 0 || !name.is_empty() {
                    form.files.push(Upload { field, name, mime, size, file });
                }
            } else {
                // An empty one costs something too.
                room = room.checked_sub(100 + field.len()).ok_or(Status(413))?;
                let mut value = Short(vec![], &mut room);
                from.part(&mut value).map_err(|e| match e.kind() {
                    io::ErrorKind::FileTooLarge => Status(413).into(),
                    _ => anyhow::Error::from(e),
                })?;
                let value = String::from_utf8_lossy(&value.0).into_owned();
                form.fields.push((field, value));
            }
        }
        Ok(form)
    }
}

impl Read for Body<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 && self.chunked {
            let mut line = String::new();
            self.from.take(1024).read_line(&mut line)?;
            // Whatever is not exactly a size could hide a second request.
            let size = line.strip_suffix("\r\n").map_or("", |l| l.split(';').next().unwrap_or("").trim_end());
            let digits = size.bytes().all(|b| b.is_ascii_hexdigit());
            let size = u64::from_str_radix(size, 16).ok().filter(|_| digits);
            self.left = size.ok_or(io::ErrorKind::InvalidData)?;
            if self.left == 0 {
                self.chunked = false;
                let mut rest = self.from.take(8192);
                while line != "\r\n" {
                    line.clear();
                    rest.read_line(&mut line)?;
                    if !line.ends_with("\r\n") {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                }
            }
        }
        if self.left == 0 || buf.is_empty() {
            return Ok(0);
        }
        let most = buf.len().min(self.left.min(1 << 30) as usize);
        let n = self.from.read(&mut buf[..most])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= n as u64;
        if self.left == 0 && self.chunked {
            let mut end = [0; 2];
            self.from.read_exact(&mut end)?;
            if end != *b"\r\n" {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        Ok(n)
    }
}

/// A form's field. Only files may be long, because only they go to the disk.
struct Short<'a>(Vec<u8>, &'a mut usize);

impl Write for Short<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        *self.1 = self.1.checked_sub(b.len()).ok_or(io::ErrorKind::FileTooLarge)?;
        self.0.write(b)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Cuts a multipart body at its marks.
struct Parts<'a, R> {
    held: Vec<u8>,
    at: usize,
    from: R,
    mark: &'a [u8],
}

impl<R: Read> Parts<'_, R> {
    fn more(&mut self) -> io::Result<()> {
        self.held.drain(..self.at);
        self.at = 0;
        let old = self.held.len();
        self.held.resize(old + (64 << 10), 0);
        let n = self.from.read(&mut self.held[old..])?;
        self.held.truncate(old + n);
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    }

    /// Behind a mark: whether a part follows.
    fn another(&mut self) -> io::Result<bool> {
        while self.held.len() - self.at < 2 {
            self.more()?;
        }
        Ok(!self.held[self.at..].starts_with(b"--") && self.line().is_ok())
    }

    fn line(&mut self) -> io::Result<Vec<u8>> {
        loop {
            if let Some(n) = util::position(&self.held[self.at..], b"\r\n") {
                let line = self.held[self.at..self.at + n].to_vec();
                self.at += n + 2;
                return Ok(line);
            }
            if self.held.len() - self.at > 16 << 10 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            self.more()?;
        }
    }

    /// Everything up to the next mark.
    fn part(&mut self, to: &mut dyn Write) -> io::Result<u64> {
        let mut size = 0;
        loop {
            let held = &self.held[self.at..];
            let (n, done) = match util::position(held, self.mark) {
                Some(n) => (n, true),
                None => (held.len().saturating_sub(self.mark.len()), false),
            };
            to.write_all(&held[..n])?;
            size += n as u64;
            self.at += n + if done { self.mark.len() } else { 0 };
            if done {
                return Ok(size);
            }
            self.more()?;
        }
    }
}

/// A file without a name, gone when it is closed.
pub fn temporary(dir: &Path) -> Result<File> {
    let path = dir.join(format!(".{}", util::token(16)));
    let mut how = File::options();
    let file = how.read(true).write(true).create_new(true).open(&path)?;
    std::fs::remove_file(path)?;
    Ok(file)
}

// --------------------------------------------------------------- responses

type Streaming = Box<dyn FnOnce(&mut dyn Write) -> io::Result<()> + Send>;
type Taking = Box<dyn FnOnce(BufReader<TcpStream>) + Send>;

pub enum Out {
    Bytes(Cow<'static, [u8]>),
    /// Part of a file: offset and length.
    File(File, u64, u64),
    /// Sent as it is written; every flush reaches the visitor.
    Stream(Streaming),
    /// Takes the connection over after the headers.
    Take(Taking),
}

pub struct Res {
    pub status: u16,
    pub head: Vec<(Cow<'static, str>, Cow<'static, str>)>,
    pub body: Out,
}

impl Res {
    pub fn new(status: u16, mime: &'static str, body: impl Into<Cow<'static, [u8]>>) -> Res {
        Res { status, head: vec![("Content-Type".into(), mime.into())], body: Out::Bytes(body.into()) }
    }

    /// A page with the shared content policy.
    pub fn html(body: String) -> Res {
        Res::new(200, "text/html; charset=utf-8", body.into_bytes())
            .with("Content-Security-Policy", html::POLICY)
            .with("Cache-Control", "no-cache")
    }

    pub fn text(body: impl Into<String>) -> Res {
        Res::new(200, "text/plain; charset=utf-8", body.into().into_bytes())
    }

    pub fn xml(mime: &'static str, body: String) -> Res {
        Res::new(200, mime, body.into_bytes())
    }

    pub fn json(value: &Value) -> Res {
        let body = serde_json::to_vec(value).unwrap_or_default();
        Res::new(200, "application/json; charset=utf-8", body)
    }

    pub fn empty(status: u16) -> Res {
        Res { status, head: vec![], body: Out::Bytes(b"".into()) }
    }

    /// After a form: the visitor loads `to` next.
    pub fn redirect(to: impl Into<String>) -> Res {
        Res::empty(303).with("Location", to.into())
    }

    pub fn stream(mime: &'static str, f: Streaming) -> Res {
        Res {
            status: 200,
            head: vec![("Content-Type".into(), mime.into()), ("X-Accel-Buffering".into(), "no".into())],
            body: Out::Stream(f),
        }
    }

    /// Ends the exchange here and gives the raw connection to `f`.
    pub fn take(upgrade: &'static str, f: Taking) -> Res {
        Res {
            status: 101,
            head: vec![("Upgrade".into(), upgrade.into()), ("Connection".into(), "upgrade".into())],
            body: Out::Take(f),
        }
    }

    /// The same for a script that goes on by itself: the answer is `value`.
    pub fn go(mut self, value: &Value) -> Res {
        self.head.retain(|h| h.0 != "Location");
        self.status = 200;
        self.body = Out::Bytes(serde_json::to_vec(value).unwrap_or_default().into());
        self.with("Content-Type", "application/json")
    }

    pub fn code(mut self, status: u16) -> Res {
        self.status = status;
        self
    }

    /// Adds a header, or replaces the one there is.
    pub fn with(mut self, name: impl Into<Cow<'static, str>>, value: impl Into<Cow<'static, str>>) -> Res {
        let (name, mut value) = (name.into(), value.into());
        // No value may start a header of its own.
        if value.contains(['\r', '\n']) {
            value = value.replace(['\r', '\n'], " ").into();
        }
        if name != "Set-Cookie" {
            self.head.retain(|h| h.0 != name);
        }
        self.head.push((name, value));
        self
    }

    /// Sets a cookie for `days`; none to drop it at the end of the session.
    pub fn cookie(self, name: &str, value: &str, days: Option<i64>) -> Res {
        let age = days.map_or(String::new(), |d| format!("; Max-Age={}", d * 86_400));
        let cookie = format!("{name}={value}; Path=/; HttpOnly; SameSite=Lax{age}");
        self.with("Set-Cookie", cookie)
    }

    /// A saved copy lasts `days`; the address must change with the content.
    pub fn keep(self, days: u32) -> Res {
        let age = days * 86_400;
        self.with("Cache-Control", format!("public, max-age={age}, immutable"))
    }

    /// Answers 304 when the visitor already has this version.
    pub fn tagged(self, tag: &str, req: &Req) -> Res {
        let tag = format!("\"{tag}\"");
        let known = req.header("if-none-match").unwrap_or("");
        let same = known.split(',').any(|t| {
            let t = t.trim();
            t.strip_prefix("W/").unwrap_or(t) == tag
        });
        let mut res = self.with("ETag", tag);
        if same && matches!(res.status, 200 | 206) {
            res.status = 304;
            res.body = Out::Bytes(b"".into());
            res.head.retain(|h| h.0 != "Content-Type");
        }
        res
    }

    /// A file, or the part of it the request asks for.
    pub fn file(req: &Req, file: File, mime: impl Into<Cow<'static, str>>) -> Result<Res> {
        let info = file.metadata()?;
        let len = info.len();
        let changed = info.modified()?.duration_since(std::time::UNIX_EPOCH)?;
        let tag = format!("{:x}-{len:x}", changed.as_millis());
        let mut res = Res {
            status: 200,
            head: vec![
                ("Accept-Ranges".into(), "bytes".into()),
                ("Last-Modified".into(), time::http(changed.as_secs() as i64).into()),
            ],
            body: Out::File(file, 0, len),
        }
        .with("Content-Type", mime);
        let fresh = req.header("if-range").is_none_or(|r| r.trim_matches('"') == tag);
        if let Some(range) = req.header("range").filter(|_| fresh) {
            match util::range(range, len) {
                Some(Some((from, to))) => {
                    res = res.with("Content-Range", format!("bytes {from}-{}/{len}", to - 1));
                    res.status = 206;
                    if let Out::File(_, at, n) = &mut res.body {
                        (*at, *n) = (from, to - from);
                    }
                }
                Some(None) => {
                    let res = Res::empty(416);
                    return Ok(res.with("Content-Range", format!("bytes */{len}")));
                }
                None => {}
            }
        }
        Ok(res.tagged(&tag, req))
    }

    /// Offers the content under a file name instead of showing it.
    pub fn attach(self, name: &str) -> Res {
        let plain = |c: char| if matches!(c, ' '..='~') && !"\"\\/%".contains(c) { c } else { '_' };
        let ascii: String = name.chars().map(plain).collect();
        let value = format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{}", util::encode(name));
        self.with("Content-Disposition", value)
    }

    fn send(self, req_method: &str, close: bool, to: &TcpStream) -> io::Result<Option<Taking>> {
        let mut to = to;
        let mut out = Vec::with_capacity(1024);
        write!(out, "HTTP/1.1 {} {}\r\n", self.status, reason(self.status))?;
        for (name, value) in &self.head {
            write!(out, "{name}: {value}\r\n")?;
        }
        if close {
            out.extend(b"Connection: close\r\n");
        }
        let bare = req_method == "HEAD" || matches!(self.status, 204 | 304);
        match &self.body {
            Out::Bytes(_) | Out::File(..) if matches!(self.status, 204 | 304) => {}
            Out::Bytes(b) => write!(out, "Content-Length: {}\r\n", b.len())?,
            Out::File(_, _, n) => write!(out, "Content-Length: {n}\r\n")?,
            Out::Stream(_) => out.extend(b"Transfer-Encoding: chunked\r\n"),
            Out::Take(_) => {}
        }
        out.extend(b"\r\n");
        match self.body {
            _ if bare => to.write_all(&out)?,
            Out::Bytes(b) if b.len() < 8 << 10 => {
                out.extend_from_slice(&b);
                to.write_all(&out)?;
            }
            Out::Bytes(b) => {
                let mut parts = [io::IoSlice::new(&out), io::IoSlice::new(&b)];
                let mut parts = &mut parts[..];
                while !parts.is_empty() {
                    match to.write_vectored(parts) {
                        Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                        Ok(n) => io::IoSlice::advance_slices(&mut parts, n),
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(e) => return Err(e),
                    }
                }
            }
            Out::File(mut file, at, n) => {
                to.write_all(&out)?;
                file.seek(SeekFrom::Start(at))?;
                if io::copy(&mut file.take(n), &mut to)? != n {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
            }
            Out::Stream(f) => {
                to.write_all(&out)?;
                let mut chunks = Chunks { to, held: vec![] };
                f(&mut chunks)?;
                chunks.flush()?;
                to.write_all(b"0\r\n\r\n")?;
            }
            Out::Take(f) => {
                to.write_all(&out)?;
                return Ok(Some(f));
            }
        }
        Ok(None)
    }
}

struct Chunks<'a> {
    to: &'a TcpStream,
    held: Vec<u8>,
}

impl Write for Chunks<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.held.extend_from_slice(b);
        if self.held.len() > 32 << 10 {
            self.flush()?;
        }
        Ok(b.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.held.is_empty() {
            let mut out = format!("{:x}\r\n", self.held.len()).into_bytes();
            out.append(&mut self.held);
            out.extend(b"\r\n");
            self.to.write_all(&out)?;
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ server

pub trait App: Send + Sync + 'static {
    fn serve(&self, req: &mut Req) -> Result<Res>;

    /// What a visitor sees instead of a page.
    fn failed(&self, status: u16) -> Res {
        Res::text(reason(status)).code(status)
    }

    /// Whether the program may end when nobody is connected; systemd starts it
    /// again at the next request.
    fn may_rest(&self) -> bool {
        true
    }
}

/// Serves until told to stop. The socket comes from systemd, or from `at`: a
/// path or an address like 127.0.0.1:8000.
pub fn run(app: impl App, at: Option<&str>) -> Result<()> {
    let handed = std::env::var("LISTEN_FDS").is_ok();
    let listener: OwnedFd = match at {
        _ if handed => unsafe { OwnedFd::from_raw_fd(3) },
        Some(path) if path.starts_with('/') => {
            let _ = std::fs::remove_file(path);
            UnixListener::bind(path).context("socket")?.into()
        }
        Some(address) => TcpListener::bind(address).context("address")?.into(),
        None => bail!("no socket: start me with systemd or name an address"),
    };
    // Any stream socket reads and writes like a TCP one.
    let listener = TcpListener::from(listener);
    let app = Arc::new(app);
    let open = Arc::new(AtomicUsize::new(0));
    let rest: Option<i32> = std::env::var("REST").ok().and_then(|s| s.parse().ok());
    loop {
        if let Some(seconds) = rest.filter(|_| handed) {
            let (fd, events) = (listener.as_raw_fd(), libc::POLLIN);
            let mut wait = libc::pollfd { fd, events, revents: 0 };
            let quiet = unsafe { libc::poll(&mut wait, 1, seconds * 1000) } == 0;
            if quiet && open.load(Relaxed) == 0 && app.may_rest() {
                return Ok(());
            }
            if quiet {
                continue;
            }
        }
        let stream = match accept(&listener) {
            Ok(stream) => stream,
            Err(e) => {
                eprintln!("<4>accept: {e}");
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        if open.fetch_add(1, Relaxed) >= CONNECTIONS {
            open.fetch_sub(1, Relaxed);
            continue;
        }
        let (app, count) = (app.clone(), open.clone());
        let work = move || {
            // Broken connections are the visitor's business, and whatever goes
            // wrong with one, its place becomes free again.
            let _ = catch_unwind(AssertUnwindSafe(|| connection(&*app, stream)));
            count.fetch_sub(1, Relaxed);
        };
        if thread(work).is_err() {
            open.fetch_sub(1, Relaxed);
        }
    }
}

/// `TcpListener::accept` insists on an internet address, which a Unix socket
/// has not.
fn accept(listener: &TcpListener) -> io::Result<TcpStream> {
    let null = std::ptr::null_mut();
    let fd = unsafe { libc::accept4(listener.as_raw_fd(), null, null as _, libc::SOCK_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { TcpStream::from_raw_fd(fd) })
}

/// A thread with a stack that suits this program.
pub fn thread(f: impl FnOnce() + Send + 'static) -> io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new().stack_size(1 << 20).spawn(f)
}

/// The same for work with a result, and room for what unpacks pictures.
pub fn thread_with<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> io::Result<std::thread::JoinHandle<T>> {
    std::thread::Builder::new().stack_size(2 << 20).spawn(f)
}

fn connection(app: &impl App, stream: TcpStream) -> io::Result<()> {
    // Unix sockets do not know this and need not.
    let _ = stream.set_nodelay(true);
    stream.set_read_timeout(Some(SILENCE))?;
    stream.set_write_timeout(Some(SILENCE))?;
    let to = stream.try_clone()?;
    let mut from = BufReader::with_capacity(16 << 10, stream);
    loop {
        let Some(mut req) = Req::read(&mut from)? else {
            return Ok(());
        };
        let res = match catch_unwind(AssertUnwindSafe(|| app.serve(&mut req))) {
            Ok(Ok(res)) => res,
            Ok(Err(e)) => match e.downcast_ref::<Status>() {
                Some(s) => app.failed(s.0),
                None => {
                    eprintln!("<3>{} failed: {e:#}", req.method);
                    app.failed(500)
                }
            },
            Err(_) => app.failed(500),
        };
        // What the page did not read of the body must not look like a request.
        let rest = io::copy(&mut (&mut req.body).take(1 << 20), &mut io::sink());
        let close = rest.is_err()
            || req.body.left > 0
            || req.body.chunked
            || req.header("connection").is_some_and(|c| c.eq_ignore_ascii_case("close"));
        if let Some(taken) = res.send(&req.method, close, &to)? {
            to.set_read_timeout(None)?;
            taken(from);
            return Ok(());
        }
        if close {
            return Ok(());
        }
    }
}

/// Files that are part of the program, under addresses that carry `?v=`.
pub fn asset(req: &Req, list: &[(&str, &'static str, &'static [u8])]) -> Option<Res> {
    let (_, mime, body) = list.iter().find(|a| a.0 == req.path)?;
    if !body.starts_with(&[31, 139]) {
        return Some(Res::new(200, mime, *body).keep(365));
    }
    let packed = req.header("accept-encoding").is_some_and(|a| a.contains("gzip"));
    let res = match packed {
        true => Res::new(200, mime, *body).with("Content-Encoding", "gzip"),
        false => Res::new(200, mime, unpacked(body)),
    };
    Some(res.with("Vary", "Accept-Encoding").keep(365))
}

/// What `build.rs` packed, for the few who cannot do it themselves.
pub fn unpacked(body: &[u8]) -> Vec<u8> {
    let inside = body.get(10..body.len().saturating_sub(8)).unwrap_or(&[]);
    miniz_oxide::inflate::decompress_to_vec(inside).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Says what it understood, and reads a body only if asked to.
    struct Echo;

    impl App for Echo {
        fn serve(&self, req: &mut Req) -> Result<Res> {
            let mut said = format!("[{} {}", req.method, req.path);
            if req.path == "/form" {
                let form = req.form(1 << 20, Some(&std::env::temp_dir()))?;
                form.fields.iter().for_each(|f| said += &format!(" {}={}", f.0, f.1));
                for mut file in form.files {
                    said += &format!(" {}:{}:{}=", file.field, file.name, file.mime);
                    file.file.read_to_string(&mut said)?;
                }
            } else if req.path != "/deaf" {
                said += &format!(" {}", String::from_utf8_lossy(&req.body(20)?));
            }
            Ok(Res::text(said + "]"))
        }

        fn failed(&self, status: u16) -> Res {
            Res::text(format!("[{status}]")).code(status)
        }
    }

    /// The answers to everything `sent` over one connection.
    fn answers(sent: &str) -> String {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut me = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        me.write_all(sent.as_bytes()).unwrap();
        me.shutdown(std::net::Shutdown::Write).unwrap();
        let _ = connection(&Echo, server.accept().unwrap().0);
        let mut said = vec![];
        let _ = me.read_to_end(&mut said);
        let said = String::from_utf8(said).unwrap();
        said.split('[').skip(1).map(|a| a.split(']').next().unwrap()).collect::<Vec<_>>().join("|")
    }

    #[test]
    fn requests_stay_apart() {
        let next = "GET /next HTTP/1.1\r\n\r\n";
        let post = |path: &str, head: &str, body: &str| {
            answers(&format!("POST {path} HTTP/1.1\r\n{head}\r\n\r\n{body}{next}"))
        };
        assert_eq!(post("/a%20b?c", "Content-Length: 4", "GET "), "POST /a b GET |GET /next ");
        assert_eq!(post("/deaf", "Content-Length: 4", "GET "), "POST /deaf|GET /next ");
        assert_eq!(post("/", "Content-Length: 99", ""), "413");
        for odd in [
            "Content-Length: x",
            "Content-Length: +4",
            "Content-Length: 4\r\nContent-Length: 4",
            "Content-Length: 4\r\nTransfer-Encoding: chunked",
            "Transfer-Encoding: gzip, chunked",
            "Content-Length : 4",
        ] {
            assert_eq!(post("/", odd, "GET "), "", "{odd}");
        }
        let chunked = "Transfer-Encoding: chunked";
        let body = "3;a=b\r\nabc\r\nA\r\n0123456789\r\n0\r\nx: y\r\n\r\n";
        assert_eq!(post("/", chunked, body), "POST / abc0123456789|GET /next ");
        assert_eq!(post("/deaf", chunked, "3\r\nabc\r\n0\r\n\r\n"), "POST /deaf|GET /next ");
        for odd in [
            "+3\r\nabc\r\n0\r\n\r\n",
            "3\nabc\r\n0\r\n\r\n",
            "3\r\nabcd\r\n0\r\n\r\n",
            "\r\n\r\n",
            "-1\r\n\r\n",
            "0\r\nx: y\n\r\n",
            "0\r\n \r\n",
            &format!("0\r\n{}\r\n", "x: y\r\n".repeat(2000)),
        ] {
            assert!(!post("/", chunked, odd).contains("next"), "{odd:?}");
            assert!(!post("/deaf", chunked, odd).contains("next"), "{odd:?}");
        }
        let long = format!("GET / HTTP/1.1\r\nx: {}\r\n\r\n{next}", "y".repeat(HEAD_LIMIT as usize));
        assert_eq!(answers(&long), "");
    }

    #[test]
    fn forms() {
        let post = |kind: &str, body: &str| {
            let n = body.len();
            answers(&format!(
                "POST /form HTTP/1.1\r\nContent-Type: {kind}\r\nContent-Length: {n}\r\n\r\n{body}"
            ))
        };
        assert_eq!(post("application/x-www-form-urlencoded", "a=1+2&b=%C3%BC"), "POST /form a=1 2 b=ü");
        let text = "--x\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\n1\r\n--\r\n--x\r\n\
            Content-Disposition: form-data; name=\"f\"; filename=\"n.txt\"\r\nContent-Type: text/plain\r\n\r\n--x\r\n--x--\r\n";
        assert_eq!(
            post("multipart/form-data; boundary=x", text),
            "POST /form a=1\r\n-- f:n.txt:text/plain=--x"
        );
        assert_eq!(post("multipart/form-data; boundary=x", &text[..text.len() - 8]), "500");
        assert_eq!(post(&format!("multipart/form-data; boundary={}", "x".repeat(71)), text), "400");
        let part = |what: &str| format!("--x\r\nContent-Disposition: form-data; name=a{what}\r\n\r\n\r\n");
        assert_eq!(post("multipart/form-data; boundary=x", &part("; filename=b").repeat(FILES + 1)), "413");
        assert_eq!(post("application/x-www-form-urlencoded", &"&".repeat(FIELDS / 100 + 1)), "413");
    }

    #[test]
    fn names_of_downloads_stay_in_their_header() {
        let res = Res::empty(200).attach("a\"\r\nb: ü\u{1b}\0.txt");
        assert_eq!(
            res.head[0].1,
            "attachment; filename=\"a___b: ___.txt\"; filename*=UTF-8''a%22%0D%0Ab%3A%20%C3%BC%1B%00.txt"
        );
    }
}
