//! What all pages share: escaping, the frame around a page, the look.

use std::fmt;

/// Pages load nothing but their own files and foreign pictures, and nobody may
/// frame them.
pub const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
    img-src 'self' https: data:; media-src 'self' https:; connect-src 'self'; \
    form-action 'self'; base-uri 'none'; frame-ancestors 'none'";

/// Files every page uses: address, type, content.
pub const SHARED: [(&str, &str, &[u8]); 2] = [
    ("/app.css", "text/css; charset=utf-8", include_bytes!("web/app.css")),
    ("/app.js", "text/javascript; charset=utf-8", include_bytes!("web/app.js")),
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

/// The links to a page's own files. Their addresses change with their content,
/// so browsers can keep them.
pub fn links(files: &[(&str, &str, &[u8])]) -> String {
    let mut out = String::new();
    for (path, mime, body) in files {
        let sum =
            body.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100_0000_01b3));
        let to = format!("{path}?v={:08x}", sum as u32 ^ (sum >> 32) as u32);
        if mime.starts_with("text/css") {
            add!(out, "<link rel=\"stylesheet\" href=\"{to}\">");
        } else if mime.starts_with("text/javascript") {
            add!(out, "<script src=\"{to}\" defer></script>");
        }
    }
    out
}

/// A page and its frame.
#[derive(Default)]
pub struct Page<'a> {
    /// The name in the corner, which leads home.
    pub app: &'a str,
    pub title: &'a str,
    /// "light", "dark", or "" for the system's.
    pub theme: &'a str,
    /// From `links`, and what else belongs in the head.
    pub head: &'a str,
    pub class: &'a str,
    /// The rest of the top bar.
    pub bar: &'a str,
    pub body: &'a str,
}

impl Page<'_> {
    pub fn render(&self) -> String {
        let mut out = String::with_capacity(self.body.len() + self.bar.len() + 1024);
        add!(out, "<!DOCTYPE html><html lang=\"en\"");
        if !self.theme.is_empty() {
            add!(out, " data-theme=\"{}\"", esc(self.theme));
        }
        let title = match self.title {
            "" => self.app.to_string(),
            title => format!("{title} · {}", self.app),
        };
        add!(
            out,
            "><head><meta charset=\"utf-8\"><title>{}</title>\
             <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
             <meta name=\"referrer\" content=\"no-referrer\">{}</head><body class=\"{}\">",
            esc(&title),
            self.head,
            self.class
        );
        if !self.app.is_empty() {
            let (app, bar) = (esc(self.app), self.bar);
            add!(out, "<header class=\"bar\"><a class=\"brand\" href=\"/\">{app}</a>{bar}</header>");
        }
        add!(out, "<main>{}</main></body></html>", self.body);
        out
    }
}

/// The page for a request that could not be answered.
pub fn failure(status: u16) -> String {
    let what = match status {
        400 => "That request makes no sense here.",
        403 => "You may not see this.",
        404 => "There is nothing here.",
        413 => "That is too large.",
        429 => "Too many tries. Wait a little.",
        _ => "Something went wrong.",
    };
    format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>{status}</title>\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">{}</head>\
         <body><main class=\"alone\"><h1>{status}</h1><p>{what}</p>\
         <p><a class=\"button\" href=\"/\">Start page</a></p></main></body></html>",
        links(&SHARED[..1])
    )
}
