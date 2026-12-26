//! Requests on Kobo's readers, which have no library for them: HTTP/1.1 with
//! TLS, and connections that stay open for the next request.

use std::cell::RefCell;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow};
use rustls::pki_types::{ServerName, UnixTime};
use rustls::time_provider::TimeProvider;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

use crate::address;
use crate::net::{Request, Transfer, Trouble};
use crate::zip::Unpacker;

const CONNECT: Duration = Duration::from_secs(15);
/// Without a byte for this long a request has failed.
const QUIET: Duration = Duration::from_secs(30);
/// Servers close what nobody uses after about a minute.
const IDLE: Duration = Duration::from_secs(50);
const HOPS: usize = 10;
const LINE: u64 = 64 << 10;
const HEADERS: usize = 200;

type Origin = (bool, String, u16);

enum Wire {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Read for Wire {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        match self {
            Wire::Plain(w) => w.read(b),
            Wire::Tls(w) => w.read(b),
        }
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

type Line = BufReader<Wire>;

/// A connection that can be used again: where to, how often the network had
/// come up by then, and since when nobody needs it.
struct Kept {
    to: (Origin, u32),
    since: Instant,
    line: Line,
}

thread_local! {
    /// The connection this thread used last.
    static KEPT: RefCell<Option<Kept>> = const { RefCell::new(None) };
}

/// Sees to it that there is a network, and tells how often it came up so
/// far; None without one. Set by the shell, which turns it off again when it
/// has been [`quiet`].
pub static ONLINE: OnceLock<Box<dyn Fn() -> Option<u32> + Send + Sync>> = OnceLock::new();
static USED: Mutex<Option<Instant>> = Mutex::new(None);

pub fn used() {
    *USED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
}

/// Requests under way.
static GOING: AtomicUsize = AtomicUsize::new(0);

struct Going;

impl Going {
    fn new() -> Going {
        GOING.fetch_add(1, SeqCst);
        Going
    }
}

impl Drop for Going {
    fn drop(&mut self) {
        used();
        GOING.fetch_sub(1, SeqCst);
    }
}

/// For how long there has been no request.
pub fn quiet() -> Duration {
    if GOING.load(SeqCst) > 0 {
        return Duration::ZERO;
    }
    let used = USED.lock().unwrap_or_else(|e| e.into_inner());
    used.map_or(Duration::MAX, |at| at.elapsed())
}

/// Sets the clock to so many seconds since 1970. Set by the shell.
pub static CLOCK: OnceLock<fn(i64)> = OnceLock::new();
/// 2026-12-25: a clock that says less has lost the time.
const LEAST: i64 = 1_798_156_800;

fn now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |t| t.as_secs() as i64)
}

/// "Sun, 06 Nov 1994 08:49:37 GMT" as seconds since 1970.
fn time(text: &str) -> Option<i64> {
    let text = std::ffi::CString::new(text).ok()?;
    let form = c"%a, %d %b %Y %H:%M:%S GMT";
    let mut time = unsafe { std::mem::zeroed() };
    let end = unsafe { libc::strptime(text.as_ptr(), form.as_ptr(), &mut time) };
    (!end.is_null()).then(|| unsafe { libc::timegm(&mut time) } as i64)
}

/// Puts the clock right by the `Date` of an answer from one's own server.
/// Nothing else does: it drifts by minutes in a year, and forgets the time
/// with an empty battery.
pub fn set_clock(date: &str) {
    let at = time(date).filter(|at| *at >= LEAST && (at - now()).abs() > 5);
    if let (Some(at), Some(set)) = (at, CLOCK.get()) {
        set(at);
    }
}

/// What to add to a clock that has lost the time, as somebody said without
/// encryption: good for looking at certificates and for nothing else.
static LOST: AtomicI64 = AtomicI64::new(0);

/// The time by which certificates are judged.
#[derive(Debug)]
struct Clock;

impl TimeProvider for Clock {
    fn current_time(&self) -> Option<UnixTime> {
        let now = now();
        let lost = if now < LEAST { LOST.load(SeqCst) } else { 0 };
        let at = Duration::from_secs(now.saturating_add(lost).max(0) as u64);
        Some(UnixTime::since_unix_epoch(at))
    }
}

/// Without the time no certificate is good. The same server tells it when
/// asked without encryption; whoever lies there gains an old certificate at
/// most. The clock itself is only set by what one's own server says later.
fn find_time(host: &str) -> Result<(), Fault> {
    let mut from = connect(&(false, host.to_string(), 80))?;
    let text = format!("HEAD / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    ask(&mut from, text.as_bytes())?;
    for _ in 0..HEADERS {
        let header = line(&mut from)?;
        let Some((name, date)) = header.split_once(':') else {
            break;
        };
        if name.eq_ignore_ascii_case("date") {
            if let Some(at) = time(date.trim()) {
                LOST.store(at.saturating_sub(now()), SeqCst);
            }
            break;
        }
    }
    Ok(())
}

/// What went wrong, for the person who waits.
enum Fault {
    Net(Trouble),
    /// The app wants no more of it; it knows why.
    Enough,
}

impl From<io::Error> for Fault {
    fn from(e: io::Error) -> Fault {
        use io::ErrorKind::*;
        let inner = e.get_ref().and_then(|e| e.downcast_ref::<rustls::Error>());
        Fault::Net(match (inner, e.kind()) {
            (Some(rustls::Error::InvalidCertificate(_)), _) => Trouble::Certificate,
            (Some(_), _) => Trouble::NotSecure,
            (_, WouldBlock | TimedOut) => Trouble::Late,
            (_, InvalidData) => Trouble::Other,
            _ => Trouble::NoConnection,
        })
    }
}

fn odd() -> Fault {
    Fault::Net(Trouble::Other)
}

/// The other provider knows post-quantum key exchange, and is several times
/// this one's size.
#[allow(deprecated)]
fn provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

fn config() -> Arc<ClientConfig> {
    static CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots = webpki_roots::TLS_SERVER_ROOTS.iter().cloned().collect();
            let roots: RootCertStore = roots;
            let provider = Arc::new(provider());
            let config = ClientConfig::builder_with_details(provider, Arc::new(Clock));
            let config = config.with_safe_default_protocol_versions();
            let config = config.expect("ring speaks TLS 1.2 and 1.3");
            Arc::new(config.with_root_certificates(roots).with_no_client_auth())
        })
        .clone()
}

fn connect((tls, host, port): &Origin) -> Result<Line, Fault> {
    let bare = host.trim_matches(['[', ']']);
    if *tls && now() < LEAST && LOST.load(SeqCst) == 0 {
        let _ = find_time(host);
    }
    let mut last = Fault::Net(Trouble::NoConnection);
    let places = (bare, *port).to_socket_addrs().into_iter().flatten();
    // One that does not answer must not keep the others waiting for long.
    for place in places.take(4) {
        let socket = match TcpStream::connect_timeout(&place, CONNECT / 2) {
            Ok(socket) => socket,
            Err(e) => {
                last = e.into();
                continue;
            }
        };
        let _ = socket.set_nodelay(true);
        socket.set_read_timeout(Some(QUIET))?;
        socket.set_write_timeout(Some(QUIET))?;
        let wire = match tls {
            false => Wire::Plain(socket),
            true => {
                let name = ServerName::try_from(bare.to_string()).map_err(|_| odd())?;
                let client = ClientConnection::new(config(), name).map_err(|_| odd())?;
                let mut wire = StreamOwned::new(client, socket);
                if let Err(e) = wire.conn.complete_io(&mut wire.sock) {
                    // Perhaps the time was wrong: asked for again.
                    LOST.store(0, SeqCst);
                    return Err(e.into());
                }
                Wire::Tls(Box::new(wire))
            }
        };
        return Ok(BufReader::with_capacity(16 << 10, wire));
    }
    Err(last)
}

fn line(from: &mut Line) -> Result<String, Fault> {
    let mut text = vec![];
    from.take(LINE).read_until(b'\n', &mut text)?;
    if text.pop() != Some(b'\n') {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
    }
    if text.last() == Some(&b'\r') {
        text.pop();
    }
    Ok(String::from_utf8_lossy(&text).into_owned())
}

/// Sends `text` and reads until the answer begins.
fn ask(from: &mut Line, text: &[u8]) -> Result<String, Fault> {
    from.get_mut().write_all(text)?;
    from.get_mut().flush()?;
    let first = line(from)?;
    match first.starts_with("HTTP/1.") {
        true => Ok(first),
        false => Err(odd()),
    }
}

/// Where the body goes: unpacked first when it is packed.
struct Sink<'a, 'b> {
    to: &'a mut Transfer<'b>,
    unpacker: Option<Unpacker>,
}

impl Sink<'_, '_> {
    fn take(&mut self, part: &[u8]) -> Result<(), Fault> {
        let to = &mut self.to;
        let wanted = match &mut self.unpacker {
            None => to.body(part),
            Some(u) => u.feed(part, |b| to.body(b)).ok_or_else(odd)?,
        };
        wanted.then_some(()).ok_or(Fault::Enough)
    }

    /// Passes `length` bytes on, or all there are.
    fn pass(&mut self, from: &mut Line, length: Option<u64>) -> Result<(), Fault> {
        let mut left = length.unwrap_or(u64::MAX);
        while left > 0 {
            let part = match from.fill_buf() {
                Ok(part) => part,
                // Many servers close a TLS connection without saying goodbye.
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof && length.is_none() => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            if part.is_empty() {
                match length {
                    None => break,
                    Some(_) => return Err(Fault::Net(Trouble::NoConnection)),
                }
            }
            let count = (part.len() as u64).min(left) as usize;
            self.take(&part[..count])?;
            from.consume(count);
            left -= count as u64;
        }
        Ok(())
    }
}

/// The answer to one request; a redirect comes back as its own answer, with
/// nothing of its body passed on when `follow` is set.
fn once(request: &Request, url: &str, bare: bool, t: &mut Transfer) -> Result<(), Fault> {
    let (origin, host, path) = address::target(url).ok_or_else(odd)?;
    let form = request.form.as_ref().filter(|_| !bare);
    let method = if form.is_some() { "POST" } else { "GET" };
    let mut text = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: brenReader/{}\r\n\
         Accept: */*\r\nAccept-Encoding: gzip\r\n",
        env!("CARGO_PKG_VERSION")
    );
    let same = address::origin(request.url).as_ref() == Some(&origin);
    let mut typed = false;
    for (name, value) in request.headers {
        // Credentials are for the server they were given for.
        let secret = ["authorization", "cookie"].contains(&&*name.to_ascii_lowercase());
        if value.contains(['\r', '\n']) || secret && !same {
            continue;
        }
        typed |= name.eq_ignore_ascii_case("content-type");
        text += &format!("{name}: {value}\r\n");
    }
    if let Some(form) = form {
        if !typed {
            text += "Content-Type: application/x-www-form-urlencoded\r\n";
        }
        text += &format!("Content-Length: {}\r\n", form.len());
    }
    text += "\r\n";
    text += form.map_or("", |f| f);

    let online = ONLINE.get().map_or(Some(0), |online| online());
    let to = (origin, online.ok_or(Fault::Net(Trouble::NoConnection))?);
    let kept = KEPT.take();
    let kept = kept.filter(|k| k.to == to && k.since.elapsed() < IDLE);
    // The other side may have closed it meanwhile.
    let again = kept.and_then(|mut kept| {
        let first = ask(&mut kept.line, text.as_bytes()).ok()?;
        Some((kept.line, first))
    });
    let (mut from, mut first) = match again {
        Some(both) => both,
        None => {
            let mut from = connect(&to.0)?;
            let first = ask(&mut from, text.as_bytes())?;
            (from, first)
        }
    };
    loop {
        t.headers.clear();
        let status = first.get(9..12).and_then(|s| s.parse().ok());
        t.status = status.ok_or_else(odd)?;
        loop {
            let header = line(&mut from)?;
            if header.is_empty() {
                break;
            }
            t.header(&header);
            if t.headers.len() > HEADERS {
                return Err(odd());
            }
        }
        if !(100..200).contains(&t.status) {
            break;
        }
        first = line(&mut from)?;
    }
    t.url = url.to_string();
    let header = |name: &str| t.headers.iter().rfind(|h| h.0 == name).map(|h| h.1.clone());
    let lower = |name: &str| header(name).unwrap_or_default().to_ascii_lowercase();
    if request.follow && next(t, url).is_some() {
        // Its body is not worth the wait; the connection goes with it.
        return Ok(());
    }
    let packed = matches!(&*lower("content-encoding"), "gzip" | "x-gzip");
    let chunked = lower("transfer-encoding").contains("chunked");
    let length = header("content-length").and_then(|n| n.parse().ok());
    let ends = lower("connection").split(',').any(|c| c.trim() == "close");
    let keep = !ends && !first.starts_with("HTTP/1.0");
    if packed {
        // The length told is that of the packed bytes.
        t.headers.retain(|h| h.0 != "content-length");
    }
    let empty = matches!(t.status, 204 | 304);
    let mut sink = Sink {
        to: t,
        unpacker: (packed && !empty).then(Unpacker::default),
    };
    if empty {
    } else if chunked {
        loop {
            let size = line(&mut from)?;
            let size = size.split(';').next().unwrap_or("").trim();
            let size = u64::from_str_radix(size, 16).map_err(|_| odd())?;
            if size == 0 {
                let mut more = 200;
                while !line(&mut from)?.is_empty() {
                    more = i32::checked_sub(more, 1)
                        .filter(|m| *m > 0)
                        .ok_or_else(odd)?;
                }
                break;
            }
            sink.pass(&mut from, Some(size))?;
            if !line(&mut from)?.is_empty() {
                return Err(odd());
            }
        }
    } else {
        sink.pass(&mut from, length)?;
    }
    if sink.unpacker.is_some_and(|u| !u.complete()) {
        return Err(Fault::Net(Trouble::NoConnection));
    }
    if keep && (empty || chunked || length.is_some()) && from.buffer().is_empty() {
        KEPT.set(Some(Kept {
            to,
            since: Instant::now(),
            line: from,
        }));
    }
    Ok(())
}

/// Where a redirect leads.
fn next(t: &Transfer, from: &str) -> Option<String> {
    let to = t.headers.iter().rfind(|h| h.0 == "location")?;
    let moved = matches!(t.status, 301 | 302 | 303 | 307 | 308);
    moved.then(|| address::join(from, &to.1)).flatten()
}

pub fn send(request: &Request, t: &mut Transfer) -> Result<Result<(), Trouble>> {
    let _going = Going::new();
    let mut url = request.url.to_string();
    address::target(&url).ok_or_else(|| anyhow!("invalid address"))?;
    let mut bare = false;
    for _ in 0..=HOPS {
        match once(request, &url, bare, t) {
            Ok(()) => {}
            Err(Fault::Enough) => return Ok(Ok(())),
            Err(Fault::Net(trouble)) => return Ok(Err(trouble)),
        }
        match next(t, &url).filter(|_| request.follow) {
            None => return Ok(Ok(())),
            Some(to) => url = to,
        }
        // As browsers and curl do; 307 and 308 send the form again.
        bare |= matches!(t.status, 301..=303);
    }
    Ok(Err(Trouble::Circles))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_read() {
        assert_eq!(time("Sun, 06 Nov 1994 08:49:37 GMT"), Some(784111777));
        assert_eq!(time("Fri, 25 Dec 2026 00:00:00 GMT"), Some(LEAST));
        assert_eq!(time("yesterday"), None);
    }
}
