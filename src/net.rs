//! HTTP for feeds, the catalog and pictures; the system's own library does it.

use std::ffi::{CStr, c_char, c_int, c_void};

use anyhow::{Result, anyhow, bail};

#[cfg(not(any(target_os = "ios", feature = "kobo")))]
use crate::curl as system;
#[cfg(target_os = "ios")]
use crate::ios as system;
#[cfg(feature = "kobo")]
use crate::web as system;

unsafe extern "C" {
    fn dlopen(name: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
}

/// Opens the first of `names` that is installed.
pub fn library(names: &[&CStr]) -> Option<*mut c_void> {
    const RTLD_NOW: c_int = 2;
    names
        .iter()
        .map(|n| unsafe { dlopen(n.as_ptr(), RTLD_NOW) })
        .find(|l| !l.is_null())
}

/// # Safety
/// `F` must be the function pointer type of the symbol called `name`.
pub unsafe fn symbol<F: Copy>(library: *mut c_void, name: &CStr) -> Option<F> {
    const { assert!(size_of::<F>() == size_of::<*mut c_void>()) };
    let p = unsafe { dlsym(library, name.as_ptr()) };
    (!p.is_null()).then(|| unsafe { std::mem::transmute_copy(&p) })
}

#[derive(Default)]
pub struct Request<'a> {
    pub url: &'a str,
    pub headers: &'a [(&'a str, &'a str)],
    /// Sent as a form when present; the request is a GET without it.
    pub form: Option<String>,
    /// More than this is refused.
    pub limit: u64,
    /// Off: a redirect comes back as its own answer.
    pub follow: bool,
    /// Told of the bytes received and expected (0 when unknown).
    pub progress: Option<&'a dyn Fn(u64, u64)>,
}

pub struct Answer {
    pub status: u16,
    /// The address that answered, after redirects.
    pub url: String,
    headers: Vec<(String, String)>,
}

impl Answer {
    pub fn header(&self, name: &str) -> Option<&str> {
        let mut found = self.headers.iter().rev();
        found.find(|h| h.0 == name).map(|h| h.1.as_str())
    }
}

/// A request on its way, for what sends it to fill in.
pub struct Transfer<'a> {
    pub status: u16,
    pub url: String,
    pub headers: Vec<(String, String)>,
    progress: Option<&'a dyn Fn(u64, u64)>,
    got: u64,
    sink: &'a mut dyn FnMut(&[u8]) -> Result<()>,
    left: u64,
    failed: Option<anyhow::Error>,
}

impl Transfer<'_> {
    pub fn header(&mut self, line: &str) {
        if let Some((name, value)) = line.split_once(':') {
            let header = (name.trim().to_ascii_lowercase(), value.trim().to_string());
            self.headers.push(header);
        }
    }

    /// Takes a piece of the body; false when no more is wanted.
    pub fn body(&mut self, part: &[u8]) -> bool {
        let result = match self.left.checked_sub(part.len() as u64) {
            None => Err(anyhow!("the server sent too much")),
            Some(left) => {
                self.left = left;
                self.got += part.len() as u64;
                if let Some(progress) = self.progress {
                    let total = self.headers.iter().find(|h| h.0 == "content-length");
                    progress(self.got, total.and_then(|h| h.1.parse().ok()).unwrap_or(0));
                }
                (self.sink)(part)
            }
        };
        self.failed = result.err();
        self.failed.is_none()
    }
}

/// Why nothing came back.
pub enum Trouble {
    Late,
    NoConnection,
    NotSecure,
    Certificate,
    Circles,
    Other,
}

/// Sends `request` and passes the body to `sink` as it arrives. Error texts
/// never hold the address: it can carry credentials or tokens.
pub fn send(request: &Request, sink: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<Answer> {
    let mut t = Transfer {
        status: 0,
        url: String::new(),
        headers: vec![],
        progress: request.progress,
        got: 0,
        sink,
        left: request.limit,
        failed: None,
    };
    let done = system::send(request, &mut t)?;
    if let Some(e) = t.failed {
        return Err(e);
    }
    match done {
        Ok(()) => Ok(Answer {
            status: t.status,
            url: t.url,
            headers: t.headers,
        }),
        Err(Trouble::Late) => bail!("the server took too long"),
        Err(Trouble::NoConnection) => bail!("no connection"),
        Err(Trouble::NotSecure) => bail!(
            "no secure connection; for one without encryption, begin the address with http://"
        ),
        Err(Trouble::Certificate) => bail!("the server's certificate could not be verified"),
        Err(Trouble::Circles) => bail!("the server redirects in circles"),
        Err(Trouble::Other) => bail!("request failed"),
    }
}

/// The body of an answer with status 200, up to `request.limit`.
pub fn fetch(request: &Request) -> Result<(Answer, Vec<u8>)> {
    let mut body = Vec::new();
    let answer = send(request, &mut |part| {
        body.extend_from_slice(part);
        Ok(())
    })?;
    match answer.status {
        200..=299 => Ok((answer, body)),
        status => Err(anyhow::Error::new(Refused(status))),
    }
}

/// An answer other than success, kept apart so callers can explain it.
#[derive(Debug)]
pub struct Refused(pub u16);
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "the server answered {}", self.0)
    }
}
impl std::error::Error for Refused {}

/// The body of `url`, up to 64 MiB.
pub fn get(url: &str) -> Result<Vec<u8>> {
    let request = Request {
        url,
        limit: 64 << 20,
        follow: true,
        ..Default::default()
    };
    Ok(fetch(&request)?.1)
}

/// Percent-encodes one form or query value.
pub fn encode(out: &mut String, text: &str) {
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => {
                out.push('%');
                for n in [b >> 4, b & 15] {
                    out.push(b"0123456789ABCDEF"[n as usize] as char);
                }
            }
        }
    }
}

/// `a=1&b=2`, for a query or a form.
pub fn pairs<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let mut out = String::new();
    for (key, value) in pairs {
        if !out.is_empty() {
            out.push('&');
        }
        encode(&mut out, key);
        out.push('=');
        encode(&mut out, value);
    }
    out
}
