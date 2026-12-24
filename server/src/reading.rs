//! How reading looks: paper, letters and lines, the same for articles and
//! books. The settings go with the account.

use anyhow::Result;
use serde_json::{Value, json};

use crate::accounts::Me;
use crate::add;
use crate::http::{Req, Res};
use crate::web;

const THEMES: [(&str, &str); 4] =
    [("dark", "Dark"), ("black", "Black"), ("light", "Light"), ("sepia", "Sepia")];
const FONTS: [(&str, &str); 3] = [("serif", "Serif"), ("sans", "Sans"), ("mono", "Mono")];
pub const COLORS: [(&str, &str); 4] =
    [("blue", "Blue"), ("yellow", "Yellow"), ("green", "Green"), ("pink", "Pink")];

/// The settings, always within their limits.
#[derive(Debug, PartialEq)]
pub struct Reading {
    pub theme: &'static str,
    pub font: &'static str,
    pub size: f64,
    pub line: f64,
    pub margin: f64,
    pub justify: bool,
    /// Books turn pages instead of scrolling.
    pub paged: bool,
    /// The colour new highlights get.
    pub color: &'static str,
}

impl Reading {
    pub fn of(me: Option<&Me>) -> Reading {
        Reading::read(&me.map_or(Value::Null, |me| me.look("reading")))
    }

    fn read(all: &Value) -> Reading {
        let one = |name: &str, list: &[(&'static str, &str)]| {
            let is = all[name].as_str().unwrap_or("");
            list.iter().find(|l| l.0 == is).unwrap_or(&list[0]).0
        };
        let number = |name: &str, usual: f64, least: f64, most: f64| {
            all[name].as_f64().unwrap_or(usual).clamp(least, most)
        };
        Reading {
            theme: one("theme", &THEMES),
            font: one("font", &FONTS),
            size: number("size", 18.0, 12.0, 36.0),
            line: number("line", 1.5, 1.0, 2.2),
            margin: number("margin", 24.0, 8.0, 96.0),
            justify: all["justify"].as_bool().unwrap_or(true),
            paged: all["paged"].as_bool().unwrap_or(true),
            color: one("color", &COLORS),
        }
    }

    /// Classes for the `body` of what is read.
    pub fn class(&self) -> String {
        format!("{} {}{}", self.theme, self.font, if self.justify { " justify" } else { "" })
    }

    /// The rest as a style sheet.
    pub fn style(&self) -> String {
        format!("body{{--size:{}px;--line-height:{};--margin:{}px}}", self.size, self.line, self.margin)
    }

    /// The form that changes them, which acts at once where scripts run.
    pub fn form(&self, back: &str, book: bool) -> String {
        let mut out = format!(
            "<form method=\"post\" action=\"/reading?back={}\" id=\"reading\"><h2>Reading settings</h2>",
            crate::util::encode(back)
        );
        choice(&mut out, "Theme", "theme", self.theme, &THEMES);
        choice(&mut out, "Font", "font", self.font, &FONTS);
        for (words, name, now, least, most, step) in [
            ("Text size", "size", self.size, 12.0, 36.0, 1.0),
            ("Line spacing", "line", self.line, 1.0, 2.2, 0.1),
            ("Margins", "margin", self.margin, 8.0, 96.0, 4.0),
        ] {
            add!(
                out,
                "<label class=\"setting\"><span>{words}</span><input type=\"range\" name=\"{name}\" min=\"{least}\" \
                 max=\"{most}\" step=\"{step}\" value=\"{now}\"><output>{now}</output></label>"
            );
        }
        let on = |on: bool| if on { "true" } else { "false" };
        choice(
            &mut out,
            "Alignment",
            "justify",
            on(self.justify),
            &[("true", "Justified"), ("false", "Left")],
        );
        if book {
            choice(&mut out, "Reading", "paged", on(self.paged), &[("true", "Pages"), ("false", "Scroll")]);
        }
        out + "<noscript><button class=\"main\">Save</button></noscript></form>"
    }
}

fn choice(out: &mut String, words: &str, name: &str, now: &str, all: &[(&str, &str)]) {
    add!(out, "<fieldset class=\"setting\"><legend>{words}</legend><span class=\"segments\">");
    for (value, words) in all {
        let on = if *value == now { " checked" } else { "" };
        add!(
            out,
            "<label><input class=\"off\" type=\"radio\" name=\"{name}\" value=\"{value}\"{on}><span>{words}</span></label>"
        );
    }
    out.push_str("</span></fieldset>");
}

/// `POST /reading`: some of the settings; the others stay.
pub fn save(req: &mut Req, me: &Me) -> Result<Res> {
    let form = req.form(16 << 10, &std::env::temp_dir())?;
    let mut all = me.look("reading");
    if !all.is_object() {
        all = json!({});
    }
    for name in ["theme", "font", "color"] {
        if form.has(name) {
            all[name] = form.get(name).into();
        }
    }
    for name in ["size", "line", "margin"] {
        if let Ok(n) = form.get(name).parse::<f64>()
            && n.is_finite()
        {
            all[name] = n.into();
        }
    }
    for name in ["justify", "paged"] {
        if form.has(name) {
            all[name] = (form.get(name) == "true").into();
        }
    }
    // Only what is known is kept.
    let r = Reading::read(&all);
    let all = json!({ "theme": r.theme, "font": r.font, "size": r.size, "line": r.line, "margin": r.margin,
        "justify": r.justify, "paged": r.paged, "color": r.color });
    crate::server().accounts.remember(me, "reading", all)?;
    let back = req.arg("back").unwrap_or_default();
    Ok(if back.is_empty() { Res::empty(204) } else { Res::redirect(web::local(&back)) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits() {
        let usual = Reading::read(&Value::Null);
        assert_eq!((usual.theme, usual.size, usual.paged), ("dark", 18.0, true));
        let odd = json!({ "theme": "\"><b>", "size": 1e9, "line": -1, "margin": "x", "color": "pink" });
        let odd = Reading::read(&odd);
        assert_eq!((odd.theme, odd.size, odd.line, odd.margin, odd.color), ("dark", 36.0, 1.0, 24.0, "pink"));
    }
}
