//! What all pages share: escaping, the policy, the files.

use std::fmt;
use std::sync::{Mutex, PoisonError};

/// Pages load nothing but their own files and foreign pictures, and nobody may
/// frame them.
pub const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
    img-src 'self' https: data:; media-src 'self' https:; connect-src 'self'; \
    form-action 'self'; base-uri 'none'; frame-ancestors 'none'";

/// A file of `web/` as `build.rs` packed it.
#[macro_export]
macro_rules! packed {
    ($name:literal) => {
        include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".gz"))
    };
}

/// Files every page uses: address, type, content.
pub const SHARED: [(&str, &str, &[u8]); 2] = [
    ("/app.css", "text/css; charset=utf-8", packed!("app.css")),
    ("/app.js", "text/javascript; charset=utf-8", packed!("app.js")),
];

pub struct Esc<'a>(&'a str);

/// Text that means itself in HTML, in quoted attributes too.
pub fn esc(text: &str) -> Esc<'_> {
    Esc(text)
}

impl fmt::Display for Esc<'_> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let mut rest = self.0;
        while let Some(at) = rest.find(['&', '<', '>', '"', '\'']) {
            f.write_str(&rest[..at])?;
            f.write_str(match rest.as_bytes()[at] {
                b'&' => "&amp;",
                b'<' => "&lt;",
                b'>' => "&gt;",
                b'"' => "&quot;",
                _ => "&#39;",
            })?;
            rest = &rest[at + 1..];
        }
        f.write_str(rest)
    }
}

/// Appends formatted text to a string.
#[macro_export]
macro_rules! add {
    ($out:expr, $($arg:tt)*) => {{
        use std::fmt::Write as _;
        let _ = write!($out, $($arg)*);
    }};
}

/// Changes with the content.
pub fn version(body: &[u8]) -> String {
    let sum =
        body.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100_0000_01b3));
    format!("{:08x}", sum as u32 ^ (sum >> 32) as u32)
}

/// The links to a page's own files. Their addresses change with their content,
/// so browsers can keep them.
pub fn links(files: &'static [(&str, &str, &[u8])]) -> String {
    static KNOWN: Mutex<Vec<(usize, String)>> = Mutex::new(vec![]);
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    let at = files.as_ptr() as usize;
    if let Some(links) = known.iter().find(|k| k.0 == at) {
        return links.1.clone();
    }
    let links = make_links(files);
    known.push((at, links.clone()));
    links
}

fn make_links(files: &[(&str, &str, &[u8])]) -> String {
    let mut out = String::new();
    for (path, mime, body) in files {
        let to = format!("{path}?v={}", version(body));
        if mime.starts_with("text/css") {
            add!(out, "<link rel=\"stylesheet\" href=\"{to}\">");
        } else if mime.starts_with("text/javascript") {
            add!(out, "<script src=\"{to}\" defer></script>");
        }
    }
    out
}
