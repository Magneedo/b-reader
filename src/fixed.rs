//! EPUBs with a fixed layout: each file is a page of a set size, drawn as its
//! style sheets say. Knows what such books are made of: boxes put in their
//! place, pictures and text. Tables, turned text, letter spacing and line
//! drawings are not among it.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Context, Result};

use crate::book::{self, Book};
use crate::dom::{self, Dom, NONE};
use crate::image::{self, Fit};
use crate::pages::{Line, Link, Look, Paper, Rect as Area};
use crate::ui::{
    Align, Canvas, Fonts, Layout, MONO, Picture, Rect, Run, SANS, SERIF, Shape, Style, rect,
};

// --- Style sheets ---

/// Cuts `s` at the characters `at` accepts, outside of quotes and brackets.
fn cut(s: &str, at: fn(char) -> bool) -> impl Iterator<Item = &str> {
    let (mut depth, mut quote) = (0, None);
    let parts = s.split(move |c: char| {
        match (quote, c) {
            (Some(q), _) if q == c => quote = None,
            (Some(_), _) => {}
            (_, '"' | '\'') => quote = Some(c),
            (_, '(') => depth += 1,
            (_, ')') => depth -= 1,
            _ => {}
        }
        depth <= 0 && quote.is_none() && at(c)
    });
    parts.map(str::trim).filter(|part| !part.is_empty())
}

/// One part of a selector: `p.note` in `div > p.note`.
#[derive(Default)]
struct Step {
    name: String,
    id: String,
    classes: Vec<String>,
    /// Right inside what the step before it found.
    direct: bool,
}

/// Declarations, and the file their addresses start from.
struct Set {
    base: String,
    /// Name, value and whether it is important.
    parts: Vec<(String, String, bool)>,
}

struct Rule {
    steps: Vec<Step>,
    weight: u32,
    set: Rc<Set>,
}

#[derive(Default)]
struct Sheet {
    rules: Vec<Rule>,
    fonts: Vec<Set>,
}

fn set(body: &str, base: &str) -> Set {
    let part = |part: &str| {
        let (name, value) = part.split_once(':')?;
        let (value, important) = match value.split_once('!') {
            Some((value, _)) => (value, true),
            None => (value, false),
        };
        let name = name.trim().trim_start_matches("-webkit-").to_lowercase();
        Some((name, value.trim().to_string(), important))
    };
    Set {
        base: base.to_string(),
        parts: cut(body, |c| c == ';').filter_map(part).collect(),
    }
}

/// The steps of a selector and how much it weighs; None for kinds that a
/// page can do without.
fn selector(s: &str) -> Option<(Vec<Step>, u32)> {
    if s.contains([':', '[', '+', '~']) {
        return None;
    }
    let (mut steps, mut weight, mut direct) = (vec![], 0, false);
    for part in s.replace('>', " > ").split_whitespace() {
        if part == ">" {
            direct = true;
            continue;
        }
        let end = part.find(['.', '#']).unwrap_or(part.len());
        let mut step = Step {
            direct: std::mem::take(&mut direct),
            ..Default::default()
        };
        if end > 0 && part != "*" {
            step.name = part[..end].trim_matches('*').to_lowercase();
            weight += 1;
        }
        let mut rest = &part[end..];
        while !rest.is_empty() {
            let to = rest[1..].find(['.', '#']).map_or(rest.len(), |n| n + 1);
            let name = rest[1..to].to_string();
            if rest.starts_with('#') {
                step.id = name;
                weight += 1 << 16;
            } else {
                step.classes.push(name);
                weight += 1 << 8;
            }
            rest = &rest[to..];
        }
        steps.push(step);
    }
    Some((steps, weight))
}

impl Sheet {
    fn read(&mut self, css: &str, base: &str) {
        let mut plain = String::new();
        let mut rest = css;
        while let Some((before, after)) = rest.split_once("/*") {
            plain += before;
            rest = after.split_once("*/").map_or("", |s| s.1);
        }
        plain += rest;
        self.rules(&plain, base);
    }

    fn rules(&mut self, css: &str, base: &str) {
        let mut rest = css;
        while let Some(at) = rest.find(['{', ';']) {
            let head = rest[..at].trim();
            let block = rest[at..].starts_with('{');
            rest = &rest[at + 1..];
            if !block {
                continue;
            }
            let mut depth = 1;
            let end = rest.find(|c| {
                depth += (c == '{') as i32 - (c == '}') as i32;
                depth == 0
            });
            let body = &rest[..end.unwrap_or(rest.len())];
            rest = end.map_or("", |end| &rest[end + 1..]);
            if let Some(media) = head.strip_prefix("@media") {
                let screen = media.contains("screen") || media.contains("all");
                // One level is what books have.
                if screen && !media.contains('(') && !body.contains("@media") {
                    self.rules(body, base);
                }
            } else if head.starts_with("@font-face") {
                self.fonts.push(set(body, base));
            } else if !head.starts_with('@') {
                let set = Rc::new(set(body, base));
                for (steps, weight) in cut(head, |c| c == ',').filter_map(selector) {
                    let set = set.clone();
                    self.rules.push(Rule { steps, weight, set });
                }
            }
        }
    }
}

fn is(dom: &Dom, n: u32, step: &Step) -> bool {
    let name = dom.name(n);
    let classes = || dom.attr(n, "class").unwrap_or("").split_whitespace();
    !name.is_empty()
        && (step.name.is_empty() || name.eq_ignore_ascii_case(&step.name))
        && (step.id.is_empty() || dom.attr(n, "id") == Some(&step.id))
        && step
            .classes
            .iter()
            .all(|class| classes().any(|c| c == class))
}

fn fits(dom: &Dom, mut n: u32, mut steps: &[Step]) -> bool {
    let above = |n: &u32| Some(dom.node(*n).parent).filter(|n| *n != NONE);
    let mut last = true;
    while !steps.is_empty() {
        // Steps joined by `>` are looked for as one. The nearest place is as
        // good as any further up, so none is tried twice.
        let from = steps.iter().rposition(|s| !s.direct).unwrap_or(0);
        let (before, part) = steps.split_at(from);
        let fit = |n: u32| {
            let mut steps = part.iter().rev();
            steps.try_fold(n, |n, step| {
                (n != NONE && is(dom, n, step)).then(|| dom.node(n).parent)
            })
        };
        let places = std::iter::successors(Some(n).filter(|n| *n != NONE), above);
        let Some(next) = places.take(if last { 1 } else { usize::MAX }).find_map(fit) else {
            return false;
        };
        (n, steps, last) = (next, before, false);
    }
    true
}

// --- Values ---

#[derive(Clone, Copy, Debug, PartialEq)]
enum Len {
    Px(f32),
    /// Of the box around it.
    Part(f32),
}

impl Len {
    fn of(self, whole: f32) -> f32 {
        match self {
            Len::Px(v) => v,
            Len::Part(v) => v * whole,
        }
    }
}

/// `em` is the size of the text; None for `auto` and the like.
fn len(s: &str, em: f32, view: [f32; 2]) -> Option<Len> {
    let at = s.find(|c: char| c.is_ascii_alphabetic() || c == '%');
    let (number, unit) = s.split_at(at.unwrap_or(s.len()));
    let unit = match unit.trim() {
        "" | "px" => 1.0,
        "em" => em,
        "ex" | "ch" => em / 2.0,
        "rem" | "pc" => 16.0,
        "pt" => 4.0 / 3.0,
        "in" => 96.0,
        "cm" => 96.0 / 2.54,
        "mm" => 96.0 / 25.4,
        "vw" => view[0] / 100.0,
        "vh" => view[1] / 100.0,
        "%" => return Some(Len::Part(number.trim().parse::<f32>().ok()? / 100.0)),
        _ => return None,
    };
    let number: f32 = number.trim().parse().ok()?;
    number.is_finite().then_some(Len::Px(number * unit))
}

/// 0xAARRGGBB.
fn color(s: &str) -> Option<u32> {
    const NAMES: [(&str, u32); 18] = [
        ("black", 0),
        ("white", 0xffffff),
        ("red", 0xff0000),
        ("green", 0x008000),
        ("blue", 0x0000ff),
        ("yellow", 0xffff00),
        ("orange", 0xffa500),
        ("purple", 0x800080),
        ("gray", 0x808080),
        ("grey", 0x808080),
        ("silver", 0xc0c0c0),
        ("navy", 0x000080),
        ("maroon", 0x800000),
        ("brown", 0xa52a2a),
        ("pink", 0xffc0cb),
        ("teal", 0x008080),
        ("olive", 0x808000),
        ("lime", 0x00ff00),
    ];
    let s = s.to_ascii_lowercase();
    if s == "transparent" || s == "none" {
        return Some(0);
    }
    if let Some(hex) = s.strip_prefix('#') {
        let v = u32::from_str_radix(hex, 16).ok()?;
        let wide = |v: u32| (v & 0xf00) << 8 | (v & 0xf0) << 4 | v & 0xf;
        return match hex.len() {
            3 => Some(0xff000000 | (wide(v) * 17)),
            6 => Some(0xff000000 | v),
            8 => Some(v.rotate_right(8)),
            _ => None,
        };
    }
    if let Some(parts) = s.strip_prefix("rgb") {
        let parts = parts.trim_start_matches('a').trim_matches(['(', ')']);
        let mut parts = parts.split([',', '/', ' ']).filter(|p| !p.is_empty());
        let mut next = |whole: f32| {
            let p = parts.next()?;
            let v = match p.strip_suffix('%') {
                Some(p) => p.parse::<f32>().ok()? / 100.0,
                None => p.parse::<f32>().ok()? / whole,
            };
            Some((v.clamp(0.0, 1.0) * 255.0).round() as u32)
        };
        let rgb = next(255.0)? << 16 | next(255.0)? << 8 | next(255.0)?;
        return Some(next(1.0).unwrap_or(255) << 24 | rgb);
    }
    let name = NAMES.iter().find(|n| n.0 == s)?;
    Some(0xff000000 | name.1)
}

/// The address in `url("…")`.
fn url(s: &str) -> Option<&str> {
    let s = s.trim().strip_prefix("url(")?;
    Some(s.split(')').next()?.trim().trim_matches(['"', '\'']))
}

/// Scale and then movement, across and down: what is kept of a transform.
type Transform = [f32; 4];

fn transform(s: &str, em: f32, view: [f32; 2]) -> Option<(Transform, [Len; 2])> {
    let (mut t, mut part) = ([1.0, 1.0, 0.0, 0.0], [0.0; 2]);
    let mut any = false;
    for call in s.split(')') {
        let Some((name, values)) = call.split_once('(') else {
            continue;
        };
        let values: Vec<Len> = cut(values, |c| c == ',' || c.is_whitespace())
            .filter_map(|v| len(v, em, view))
            .collect();
        let get = |i: usize| values.get(i).map_or(0.0, |v| v.of(1.0));
        let mut shift = |axis: usize, by: Option<&Len>| match by {
            Some(Len::Px(v)) => t[axis + 2] += t[axis] * v,
            Some(Len::Part(v)) => part[axis] += t[axis] * v,
            None => {}
        };
        any = true;
        match name.trim() {
            "translate" | "translate3d" => {
                shift(0, values.first());
                shift(1, values.get(1));
            }
            "translateX" => shift(0, values.first()),
            "translateY" => shift(1, values.first()),
            "scale" => {
                t[0] *= get(0);
                t[1] *= if values.len() > 1 { get(1) } else { get(0) };
            }
            "scaleX" => t[0] *= get(0),
            "scaleY" => t[1] *= get(0),
            "matrix" if values.len() == 6 => {
                shift(0, values.get(4));
                shift(1, values.get(5));
                t[0] *= get(0).hypot(get(1));
                t[1] *= get(2).hypot(get(3));
            }
            _ => {}
        }
    }
    let part = part.map(Len::Part);
    any.then_some((t, part))
}

// --- Looks of an element ---

/// What an element passes on to those inside it.
#[derive(Clone)]
struct Text {
    style: Style,
    color: u32,
    /// Line height as a multiple of the size, or in pixels; None is up to
    /// the font.
    line: Option<Result<f32, f32>>,
    align: Align,
    indent: f32,
    /// Keeps its line breaks and spaces; does not wrap.
    kept: bool,
    whole: bool,
    hidden: bool,
    underline: bool,
    strike: bool,
    upper: bool,
    rise: f32,
    opacity: f32,
    link: Option<Rc<str>>,
    /// The higher ones are drawn over the others.
    layer: (i32, bool),
    depth: u16,
}

#[derive(Clone, Copy, PartialEq)]
enum Show {
    No,
    Block,
    Inline,
    /// A box in a line of text.
    Atom,
}

#[derive(Clone, Copy, PartialEq)]
enum Fill {
    Stretch,
    Contain,
    Cover,
    /// As large as the picture is.
    Natural,
}

#[derive(Clone)]
struct Frame {
    show: Show,
    /// Out of the text, or only moved.
    absolute: bool,
    relative: bool,
    // Top, right, bottom and left, as style sheets have them.
    inset: [Option<Len>; 4],
    margin: [Option<Len>; 4],
    padding: [Option<Len>; 4],
    size: [Option<Len>; 2],
    most: [Option<Len>; 2],
    /// Padding counts as part of the size.
    outer: bool,
    clip: bool,
    back: u32,
    picture: Option<String>,
    fill: Fill,
    transform: Option<(Transform, [Len; 2])>,
    origin: [Len; 2],
}

/// Values for the four sides from one to four of them.
fn sides(all: &[Option<Len>]) -> [Option<Len>; 4] {
    let get = |i: usize, or: usize| *all.get(i).or(all.get(or)).unwrap_or(&None);
    let (top, right) = (get(0, 0), get(1, 0));
    let left = if all.len() > 3 { all[3] } else { right };
    [top, right, get(2, 0), left]
}

const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];

// --- Laying out ---

enum Kind {
    Fill(u32),
    Picture(String, Fill, f32),
    /// The text, and how much larger than laid out it is drawn.
    Text(Box<(String, Layout)>, f32),
    Link(Rc<str>),
}

struct Thing {
    /// What is drawn later has the higher one; the last is its element.
    layer: (i32, bool, u32),
    area: Rect,
    clip: Rect,
    kind: Kind,
}

struct Page {
    size: [f32; 2],
    things: Vec<Thing>,
}

/// An element that waits for the size of the box it is placed in.
struct Later {
    n: u32,
    text: Text,
    frame: Frame,
    /// Where it would be in the text.
    at: (f32, f32),
}

/// Text and boxes that stand in lines, collected until the next block.
#[derive(Default)]
struct Lines {
    text: String,
    runs: Vec<Run>,
    links: Vec<(usize, usize, Rc<str>)>,
    first: u32,
    /// Boxes among the text: their things.
    atoms: Vec<Range<usize>>,
    y: f32,
    /// Margin below the last block.
    gap: f32,
    width: f32,
}

impl Lines {
    fn add(&mut self, n: u32, s: &str, text: &Text) {
        let from = self.text.len();
        for c in s.chars() {
            if text.kept || !c.is_whitespace() || c == '\u{a0}' {
                if self.text.is_empty() {
                    self.first = n;
                }
                match text.upper {
                    true => self.text.extend(c.to_uppercase()),
                    false => self.text.push(c),
                }
            } else if !self.text.is_empty() && !self.text.ends_with([' ', '\n']) {
                self.text.push(' ');
            }
        }
        self.run(from, text);
    }

    fn run(&mut self, from: usize, text: &Text) {
        let to = self.text.len();
        if to == from {
            return;
        }
        if let Some(link) = &text.link {
            self.links.push((from, to, link.clone()));
        }
        let alpha = ((text.color >> 24) as f32 * text.opacity) as u32;
        let alpha = if text.hidden { 0 } else { alpha };
        self.runs.push(Run {
            rise: text.rise,
            underline: text.underline,
            strike: text.strike,
            ..Run::new(to, text.style, text.color & 0xffffff | alpha << 24)
        });
    }
}

struct Flow<'a> {
    dom: &'a Dom<'a>,
    book: &'a Book,
    file: &'a str,
    sheets: &'a [Rc<Sheet>],
    families: &'a HashMap<String, u8>,
    fonts: &'a mut Fonts,
    view: [f32; 2],
    things: Vec<Thing>,
    later: Vec<Later>,
    /// Looks for the width something needs, so its parts need not.
    measuring: bool,
}

/// Elements deeper than this are left out.
const DEEPEST: u16 = 200;

impl Flow<'_> {
    fn family(&self, names: &str) -> Option<u8> {
        let mut guess = None;
        for name in cut(names, |c| c == ',') {
            let name = name.trim_matches(['"', '\'']).to_lowercase();
            let sans = ["sans", "arial", "helvet", "verdana", "futura", "gothic"];
            match &*name {
                "serif" => return Some(SERIF),
                "sans-serif" | "system-ui" => return Some(SANS),
                "monospace" => return Some(MONO),
                _ => {}
            }
            if let Some(family) = self.families.get(&name) {
                return Some(*family);
            }
            guess = guess.or(Some(match name {
                n if n.contains("mono") || n.contains("courier") => MONO,
                n if sans.iter().any(|s| n.contains(s)) => SANS,
                _ => SERIF,
            }));
        }
        guess
    }

    fn style(&self, n: u32, above: &Text) -> (Text, Frame) {
        let dom = self.dom;
        let name = dom.name(n);
        let mut text = Text {
            depth: above.depth + 1,
            ..above.clone()
        };
        let zero = Some(Len::Px(0.0));
        let mut frame = Frame {
            show: Show::Block,
            absolute: false,
            relative: false,
            inset: [None; 4],
            margin: [zero; 4],
            padding: [zero; 4],
            size: [None; 2],
            most: [None; 2],
            outer: false,
            clip: false,
            back: 0,
            picture: None,
            fill: Fill::Natural,
            transform: None,
            origin: [Len::Part(0.5); 2],
        };
        let mut above_below = 0.0;
        match name {
            "head" | "script" | "style" | "title" | "template" | "noscript" | "audio" | "video"
            | "iframe" | "object" | "rt" | "rp" => frame.show = Show::No,
            "img" | "svg" => {
                (frame.show, frame.fill) = (Show::Atom, Fill::Stretch);
                let size = |name| len(dom.attr(n, name)?, text.style.size, self.view);
                frame.size = [size("width"), size("height")];
            }
            "a" | "abbr" | "b" | "bdi" | "bdo" | "big" | "cite" | "code" | "del" | "dfn" | "em"
            | "font" | "i" | "ins" | "kbd" | "label" | "mark" | "q" | "rb" | "ruby" | "s"
            | "samp" | "small" | "span" | "strike" | "strong" | "sub" | "sup" | "time" | "tt"
            | "u" | "var" => frame.show = Show::Inline,
            "p" | "ul" | "ol" | "dl" | "pre" | "blockquote" | "figure" => above_below = 1.0,
            "body" => frame.margin = [Some(Len::Px(8.0)); 4],
            _ => {}
        }
        match name {
            "b" | "strong" | "th" => text.style.bold = true,
            "i" | "em" | "cite" | "dfn" | "var" => text.style.italic = true,
            "code" | "kbd" | "samp" | "tt" | "pre" => text.style.family = MONO,
            "small" => text.style.size *= 0.83,
            "big" => text.style.size *= 1.2,
            "u" | "ins" => text.underline = true,
            "s" | "del" | "strike" => text.strike = true,
            "center" => text.align = Align::Center,
            "sup" | "sub" => {
                let up = if name == "sup" { 0.33 } else { -0.2 };
                text.rise += text.style.size * up;
                text.style.size *= 0.83;
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = (name.as_bytes()[1] - b'1') as usize;
                text.style.size *= [2.0, 1.5, 1.17, 1.0, 0.83, 0.67][level];
                text.style.bold = true;
                above_below = [0.67, 0.83, 1.0, 1.33, 1.67, 2.33][level];
            }
            "a" if let Some(href) = dom.attr(n, "href") => {
                text.link = Some(href.into());
                (text.color, text.underline) = (0xff0000ee, true);
            }
            _ => {}
        }

        let own = set(dom.attr(n, "style").unwrap_or(""), self.file);
        let rules = self.sheets.iter().flat_map(|s| &s.rules);
        let rules = rules.filter(|r| fits(dom, n, &r.steps));
        // Drawings say some of it in attributes.
        const DRAWN: [&str; 7] = [
            "fill",
            "font-family",
            "font-size",
            "font-style",
            "font-weight",
            "text-anchor",
            "transform",
        ];
        let attrs = dom.attrs(n).iter().filter(|a| DRAWN.contains(&&*a.0));
        let attrs = attrs.map(|a| (a.0.to_string(), a.1.to_string(), false));
        let drawn = Set {
            base: String::new(),
            parts: attrs.collect(),
        };
        let sets = rules.map(|r| (r.weight, &*r.set));
        let sets = sets.chain([(0, &drawn), (u32::MAX, &own)]);
        let mut found: Vec<(bool, u32, &str, &str, &str)> = vec![];
        for (weight, set) in sets {
            let parts = set.parts.iter();
            found.extend(parts.map(|p| (p.2, weight, &*set.base, &*p.0, &*p.1)));
        }
        found.sort_by_key(|f| (f.0, f.1));

        // The size of the text first: others are measured in it.
        for (.., name, value) in &found {
            self.font(name, value, above, &mut text);
        }
        let em = text.style.size;
        if above_below > 0.0 {
            let side = matches!(name, "blockquote" | "figure") as u8 as f32 * 40.0;
            let (up, side) = (Some(Len::Px(above_below * em)), Some(Len::Px(side)));
            frame.margin = [up, side, up, side];
            if matches!(name, "ul" | "ol") {
                frame.padding[3] = Some(Len::Px(40.0));
            }
        }
        for (_, _, base, name, value) in found {
            self.declare(name, value, base, em, &mut text, &mut frame);
        }
        if frame.absolute || frame.relative {
            text.layer.1 = true;
        }
        (text, frame)
    }

    /// The declarations about fonts.
    fn font(&self, name: &str, value: &str, above: &Text, text: &mut Text) {
        let style = &mut text.style;
        let lower = value.to_ascii_lowercase();
        match name {
            "font-size" => {
                style.size = match &*lower {
                    "medium" => 16.0,
                    "small" => 13.0,
                    "x-small" => 10.0,
                    "large" => 18.0,
                    "x-large" => 24.0,
                    "xx-large" => 32.0,
                    "smaller" => above.style.size * 0.83,
                    "larger" => above.style.size * 1.2,
                    other => match len(other, above.style.size, self.view) {
                        Some(size) => size.of(above.style.size).max(0.0),
                        None => return,
                    },
                }
            }
            "font-weight" => {
                style.bold = lower.starts_with("bold") || lower.parse().is_ok_and(|w: f32| w > 550.)
            }
            "font-style" => style.italic = lower == "italic" || lower == "oblique",
            "font-family" => style.family = self.family(value).unwrap_or(style.family),
            "font" => {
                // Looks, then size and line height, then the names.
                let sized = |w: &&str| w.starts_with(|c: char| c.is_ascii_digit() || c == '.');
                let weight = |w: &str| w.len() == 3 && w.ends_with("00");
                let mut words = value.split_whitespace();
                (style.bold, style.italic) = (false, false);
                let size = words.by_ref().find(|w| {
                    match *w {
                        "italic" | "oblique" => style.italic = true,
                        w if w.starts_with("bold") || weight(w) && w > "550" => style.bold = true,
                        _ => {}
                    }
                    sized(w) && !weight(w)
                });
                let names = words.collect::<Vec<_>>().join(" ");
                let (size, line) = size
                    .unwrap_or("")
                    .split_once('/')
                    .unwrap_or((size.unwrap_or(""), "normal"));
                self.font("font-size", size, above, text);
                self.font("font-family", &names, above, text);
                self.line(line, text);
            }
            _ => {}
        }
    }

    fn line(&self, value: &str, text: &mut Text) {
        let size = text.style.size;
        text.line = match value.parse::<f32>() {
            Ok(times) => Some(Ok(times)),
            Err(_) => len(value, size, self.view).map(|l| Err(l.of(size))),
        };
    }

    fn declare(
        &self,
        name: &str,
        value: &str,
        base: &str,
        em: f32,
        text: &mut Text,
        frame: &mut Frame,
    ) {
        let size = |v: &str| len(v, em, self.view);
        let all = || {
            cut(value, char::is_whitespace)
                .map(size)
                .collect::<Vec<_>>()
        };
        let align = match value {
            "center" => Align::Center,
            "right" | "end" => Align::Right,
            "justify" => Align::Justify,
            _ => Align::Left,
        };
        let one_side = |name: &str, all: &mut [Option<Len>; 4]| {
            if let Some(i) = SIDES.iter().position(|side| name.ends_with(side)) {
                all[i] = size(value);
            }
        };
        match name {
            "display" => {
                frame.show = match value {
                    "none" => Show::No,
                    "inline" if frame.show == Show::Block => Show::Inline,
                    "inline" => frame.show,
                    "inline-block" | "inline-flex" | "inline-table" => Show::Atom,
                    _ => Show::Block,
                }
            }
            "position" => {
                frame.absolute = matches!(value, "absolute" | "fixed");
                frame.relative = value == "relative";
            }
            "top" | "right" | "bottom" | "left" => one_side(name, &mut frame.inset),
            "inset" => frame.inset = sides(&all()),
            "margin" => frame.margin = sides(&all()),
            "padding" => frame.padding = sides(&all()),
            _ if name.starts_with("margin-") => one_side(name, &mut frame.margin),
            _ if name.starts_with("padding-") => one_side(name, &mut frame.padding),
            "width" => frame.size[0] = size(value),
            "height" => frame.size[1] = size(value),
            "max-width" => frame.most[0] = size(value),
            "max-height" => frame.most[1] = size(value),
            "box-sizing" => frame.outer = value == "border-box",
            "overflow" => frame.clip = value != "visible",
            "z-index" => {
                if let Ok(z) = value.parse() {
                    text.layer.0 = z;
                }
            }
            "opacity" => text.opacity *= value.parse::<f32>().map_or(1.0, |v| v.clamp(0.0, 1.0)),
            "visibility" => text.hidden = value == "hidden",
            "color" | "fill" => text.color = color(value).unwrap_or(text.color),
            "text-anchor" => {
                text.align = match value {
                    "middle" => Align::Center,
                    "end" => Align::Right,
                    _ => Align::Left,
                }
            }
            "background" | "background-color" | "background-image" => {
                for part in cut(value, |c| c.is_whitespace() || c == '/') {
                    if let Some(address) = url(part) {
                        frame.picture = Some(book::join(base, address).0);
                    } else if let Some(color) = color(part) {
                        frame.back = color;
                    }
                    self.declare("background-size", part, base, em, text, frame);
                }
            }
            "background-size" | "object-fit" => match value {
                "contain" | "scale-down" => frame.fill = Fill::Contain,
                "cover" => frame.fill = Fill::Cover,
                "100%" | "100% 100%" | "fill" => frame.fill = Fill::Stretch,
                _ => {}
            },
            "transform" => frame.transform = transform(value, em, self.view),
            "transform-origin" => {
                let part = |v: &str| match v {
                    "left" | "top" => Len::Part(0.0),
                    "right" | "bottom" => Len::Part(1.0),
                    v => size(v).unwrap_or(Len::Part(0.5)),
                };
                for (to, v) in frame.origin.iter_mut().zip(value.split_whitespace()) {
                    *to = part(v);
                }
            }
            "line-height" => self.line(value, text),
            "text-align" => text.align = align,
            "text-indent" => {
                text.indent = size(value).map_or(0.0, |v| v.of(self.view[0]));
            }
            "text-transform" => text.upper = value == "uppercase",
            "text-decoration" | "text-decoration-line" => {
                text.underline = value.contains("underline");
                text.strike = value.contains("line-through");
            }
            "vertical-align" => match value {
                "super" => text.rise = em * 0.33,
                "sub" => text.rise = em * -0.2,
                _ => {}
            },
            "white-space" => {
                text.kept = value.starts_with("pre");
                text.whole = matches!(value, "nowrap" | "pre");
            }
            _ => {}
        }
    }

    fn push(&mut self, n: u32, text: &Text, area: Rect, kind: Kind) {
        const ALL: Rect = rect(-1e6, -1e6, 2e6, 2e6);
        if !text.hidden && !self.measuring {
            self.things.push(Thing {
                layer: (text.layer.0, text.layer.1, n),
                area,
                clip: ALL,
                kind,
            });
        }
    }

    /// Scales things around a point and moves them.
    fn shift(&mut self, things: Range<usize>, around: (f32, f32), [kx, ky, x, y]: Transform) {
        let place = |r: &mut Rect| {
            *r = rect(
                around.0 + (r.x - around.0) * kx + x,
                around.1 + (r.y - around.1) * ky + y,
                r.w * kx,
                r.h * ky,
            );
        };
        for thing in &mut self.things[things] {
            place(&mut thing.area);
            place(&mut thing.clip);
            if let Kind::Text(_, scale) = &mut thing.kind {
                *scale *= kx;
            }
        }
    }

    /// Lays out an element with its top left corner at `at`; `room` is what
    /// it measures itself by. With `most` it is only as wide as it needs to
    /// be. Returns its width and height without the margins.
    fn element(
        &mut self,
        n: u32,
        (text, frame): (&Text, &Frame),
        at: (f32, f32),
        room: (f32, Option<f32>),
        most: Option<f32>,
    ) -> (f32, f32) {
        if text.depth > DEEPEST {
            return (0.0, 0.0);
        }
        let from = self.things.len();
        let [top, right, bottom, left] = frame.padding.map(|p| p.map_or(0.0, |p| p.of(room.0)));
        let (across, down) = (left + right, top + bottom);
        let known = |i: usize, all: &[Option<Len>; 2]| match (all[i], i, room.1) {
            (Some(Len::Px(v)), ..) => Some(v),
            (Some(Len::Part(v)), 0, _) => Some(v * room.0),
            (Some(Len::Part(v)), _, Some(h)) => Some(v * h),
            _ => None,
        };
        let less = |v: f32, by: f32| if frame.outer { (v - by).max(0.0) } else { v };
        let mut width = known(0, &frame.size).map(|w| less(w, across));
        let height = known(1, &frame.size).map(|h| less(h, down));
        let limits = [known(0, &frame.most), known(1, &frame.most)];
        let positioned = frame.absolute || frame.relative || frame.transform.is_some();
        let outer = positioned.then(|| std::mem::take(&mut self.later));

        let place = |w: f32| rect(at.0 + left, at.1 + top, w, height.unwrap_or(0.0));
        let (w, h) = if matches!(self.dom.name(n), "img" | "svg") {
            self.picture(
                n,
                (text, frame),
                place(0.0),
                (width, height),
                room.0,
                limits,
            )
        } else {
            let limit = limits[0].unwrap_or(f32::MAX);
            if width.is_none()
                && let Some(most) = most
                && !self.measuring
            {
                self.measuring = true;
                let used = self
                    .inside(n, text, place((most - across).min(limit)), height)
                    .0;
                self.measuring = false;
                self.later.clear();
                width = Some(used + 0.5);
            }
            let free = || {
                let sides = [frame.margin[1], frame.margin[3]];
                let sides = sides.iter().flatten().map(|m| m.of(room.0));
                (most.unwrap_or(room.0 - sides.sum::<f32>()) - across).max(0.0)
            };
            let w = width.unwrap_or_else(free).min(limit);
            let (used, tall) = self.inside(n, text, place(w), height);
            let w = match (self.measuring && width.is_none(), most) {
                // As wide as it will be then.
                (true, Some(_)) => used + 0.5,
                (true, None) => used,
                _ => w,
            };
            (w, height.unwrap_or(tall).min(limits[1].unwrap_or(f32::MAX)))
        };
        let area = rect(at.0, at.1, w + across, h + down);
        if frame.back >> 24 > 0 {
            let alpha = ((frame.back >> 24) as f32 * text.opacity) as u32;
            let color = frame.back & 0xffffff | alpha << 24;
            self.push(n, text, area, Kind::Fill(color));
        }
        if let Some(path) = &frame.picture {
            let kind = Kind::Picture(path.clone(), frame.fill, text.opacity);
            self.push(n, text, area, kind);
        }
        if let Some(link) = text.link.as_ref().filter(|_| frame.show != Show::Inline) {
            self.push(n, text, area, Kind::Link(link.clone()));
        }
        if let Some(outer) = outer {
            self.place(area);
            self.later = outer;
        }
        if frame.clip {
            for thing in &mut self.things[from..] {
                thing.clip = thing.clip.common(&area);
            }
        }
        if let Some((mut t, part)) = frame.transform {
            t[2] += part[0].of(area.w);
            t[3] += part[1].of(area.h);
            let [x, y] = frame.origin;
            self.shift(
                from..self.things.len(),
                (at.0 + x.of(area.w), at.1 + y.of(area.h)),
                t,
            );
        }
        if frame.relative {
            let [top, right, bottom, left] = frame.inset;
            let by = |near: Option<Len>, far: Option<Len>, whole: f32| match (near, far) {
                (Some(near), _) => near.of(whole),
                (_, Some(far)) => -far.of(whole),
                _ => 0.0,
            };
            let y = by(top, bottom, room.1.unwrap_or(0.0));
            self.shift(
                from..self.things.len(),
                at,
                [1.0, 1.0, by(left, right, room.0), y],
            );
        }
        (area.w, area.h)
    }

    /// Puts the elements that waited into the box they belong to.
    fn place(&mut self, all: Rect) {
        for mut later in std::mem::take(&mut self.later) {
            let frame = &mut later.frame;
            let resolve = |v: Option<Len>, whole: f32| v.map(|v| v.of(whole));
            let [top, right, bottom, left] = frame.inset;
            let (left, right) = (resolve(left, all.w), resolve(right, all.w));
            let (top, bottom) = (resolve(top, all.h), resolve(bottom, all.h));
            let [m_top, m_right, m_bottom, m_left] = frame.margin.map(|m| resolve(m, all.w));
            let used = |a: Option<f32>, b: Option<f32>| a.unwrap_or(0.0) + b.unwrap_or(0.0);
            let picture = matches!(self.dom.name(later.n), "img" | "svg");
            let mut fill = |i: usize, near: Option<f32>, far: Option<f32>, rest: f32| {
                if !picture && frame.size[i].is_none() && near.is_some() && far.is_some() {
                    frame.size[i] = Some(Len::Px((rest - used(near, far)).max(0.0)));
                    frame.outer = true;
                }
            };
            fill(0, left, right, all.w - used(m_left, m_right));
            fill(1, top, bottom, all.h - used(m_top, m_bottom));
            // Another font may need a little more room than there is.
            let most = (all.w - used(left, right)).max(1.0) * 1.1;
            let from = self.things.len();
            let looks = (&later.text, &later.frame);
            let room = (all.w, Some(all.h));
            let (w, h) = self.element(later.n, looks, (0.0, 0.0), room, Some(most));
            let along = |start: f32, whole: f32, own: f32, still: f32, ends, margins| {
                let (before, after): (Option<f32>, Option<f32>) = margins;
                match ends {
                    (Some(a), Some(b)) if before.is_none() && after.is_none() => {
                        start + a + (whole - a - b - own) / 2.0
                    }
                    (Some(a), _) => start + a + before.unwrap_or(0.0),
                    (_, Some(b)) => start + whole - b - after.unwrap_or(0.0) - own,
                    _ => still + before.unwrap_or(0.0),
                }
            };
            let x = along(
                all.x,
                all.w,
                w,
                later.at.0,
                (left, right),
                (m_left, m_right),
            );
            let y = along(
                all.y,
                all.h,
                h,
                later.at.1,
                (top, bottom),
                (m_top, m_bottom),
            );
            self.shift(from..self.things.len(), (0.0, 0.0), [1.0, 1.0, x, y]);
        }
    }

    /// A picture, or the pictures in a drawing.
    fn picture(
        &mut self,
        n: u32,
        (text, frame): (&Text, &Frame),
        at: Rect,
        size: (Option<f32>, Option<f32>),
        room: f32,
        limits: [Option<f32>; 2],
    ) -> (f32, f32) {
        let dom = self.dom;
        let drawing = dom.name(n) == "svg";
        let source = |n: u32| {
            let src = dom.attr(n, "src").or_else(|| dom.attr(n, "href"))?;
            Some(book::join(self.file, src).0)
        };
        let path = source(n).unwrap_or_default();
        let shape = match drawing {
            true => view_box(dom, n),
            false => {
                let bytes = self.book.resource(&path);
                let size = bytes.and_then(|b| image::size(&b)).ok();
                size.map(|(w, h)| [0.0, 0.0, w as f32, h as f32])
            }
        };
        let own = shape.filter(|s| s[2] > 0.0 && s[3] > 0.0);
        let ratio = own.map_or(1.0, |s| s[3] / s[2]);
        let (mut w, mut h) = match size {
            (Some(w), Some(h)) => (w, h),
            (Some(w), None) => (w, w * ratio),
            (None, Some(h)) => (h / ratio, h),
            _ if drawing => (room, room * ratio),
            _ => own.map_or((0.0, 0.0), |s| (s[2], s[3])),
        };
        if let Some(most) = limits[0].filter(|most| *most < w) {
            h = if size.1.is_none() { h * most / w } else { h };
            w = most;
        }
        if let Some(most) = limits[1].filter(|most| *most < h) {
            w = if size.0.is_none() { w * most / h } else { w };
            h = most;
        }
        let area = rect(at.x, at.y, w, h);
        if !drawing {
            self.push(n, text, area, Kind::Picture(path, frame.fill, text.opacity));
            return (w, h);
        }
        let [x, y, vw, vh] = own.unwrap_or([0.0, 0.0, w, h]);
        let (mut kx, mut ky) = (w / vw, h / vh);
        if dom.attr(n, "preserveaspectratio") != Some("none") {
            (kx, ky) = (kx.min(ky), kx.min(ky));
        }
        let left = area.x + (w - vw * kx) / 2.0;
        let top = area.y + (h - vh * ky) / 2.0;
        let from = self.things.len();
        let black = Text {
            color: 0xff000000,
            align: Align::Left,
            ..text.clone()
        };
        self.drawing(n, &black, (vw, vh), &mut (0.0, 0.0));
        self.shift(
            from..self.things.len(),
            (0.0, 0.0),
            [kx, ky, left - x * kx, top - y * ky],
        );
        (w, h)
    }

    /// The pictures, text and boxes in a drawing; text goes on from `pen`.
    fn drawing(&mut self, n: u32, above: &Text, whole: (f32, f32), pen: &mut (f32, f32)) {
        let dom = self.dom;
        if above.depth > DEEPEST {
            return;
        }
        let view = self.view;
        let numbers = |n: u32, name: &str| -> Vec<f32> {
            let list = dom.attr(n, name).unwrap_or("");
            let list = list.split([' ', ',']).filter(|v| !v.is_empty());
            let list = list.map(|v| len(v, above.style.size, view));
            list.flatten().map(|v| v.of(whole.0)).collect()
        };
        let places = numbers(n, "x");
        for c in dom.children(n) {
            let name = dom.name(c);
            if name.is_empty() {
                if matches!(dom.name(n), "text" | "tspan" | "a") {
                    self.drawn_text(c, above, &places, pen);
                }
                continue;
            }
            let (text, frame) = self.style(c, above);
            let from = self.things.len();
            let get = |name, whole: f32| {
                let v = len(dom.attr(c, name)?, text.style.size, view)?;
                Some(v.of(whole))
            };
            // Text has a place for each letter; the first is where it begins.
            let first = |name| numbers(c, name).first().copied();
            let (x, y) = match name {
                "text" | "tspan" => (first("x"), first("y")),
                _ => (get("x", whole.0), get("y", whole.1)),
            };
            let (w, h) = (get("width", whole.0), get("height", whole.1));
            let area = rect(
                x.unwrap_or(0.0),
                y.unwrap_or(0.0),
                w.unwrap_or(whole.0),
                h.unwrap_or(whole.1),
            );
            match name {
                _ if frame.show == Show::No => {}
                "image" => {
                    let fill = match dom.attr(c, "preserveaspectratio") {
                        Some("none") => Fill::Stretch,
                        _ => Fill::Contain,
                    };
                    let path = book::join(self.file, dom.attr(c, "href").unwrap_or("")).0;
                    self.push(c, &text, area, Kind::Picture(path, fill, text.opacity));
                }
                "rect" if w.is_some() && h.is_some() => {
                    let alpha = ((text.color >> 24) as f32 * text.opacity) as u32;
                    let color = text.color & 0xffffff | alpha << 24;
                    self.push(c, &text, area, Kind::Fill(color));
                }
                "g" | "a" | "switch" | "text" | "tspan" => {
                    let start = if name == "text" { (0.0, 0.0) } else { *pen };
                    *pen = (x.unwrap_or(start.0), y.unwrap_or(start.1));
                    pen.0 += first("dx").unwrap_or(0.0);
                    pen.1 += first("dy").unwrap_or(0.0);
                    self.drawing(c, &text, whole, pen);
                }
                _ => {}
            }
            if let Some((t, _)) = frame.transform {
                self.shift(from..self.things.len(), (0.0, 0.0), t);
            }
        }
    }

    /// A line of text in a drawing; `places` says where its letters begin.
    fn drawn_text(&mut self, n: u32, text: &Text, places: &[f32], pen: &mut (f32, f32)) {
        let mut lines = Lines::default();
        lines.add(n, &self.dom.node(n).text, text);
        if lines.text.trim().is_empty() {
            return;
        }
        let shape = Shape {
            line_height: 1.2,
            ..Shape::new(1e6)
        };
        let mut layout = self.fonts.layout(&lines.text, &lines.runs, shape);
        let line = &mut layout.lines[0];
        for piece in &mut line.pieces {
            // Words keep their place, also when the font is another one.
            let letter = lines.text[..piece.from as usize].chars().count();
            if let (Some(x), Some(first)) = (places.get(letter), places.first()) {
                piece.x = x - first;
            }
        }
        let last = line
            .pieces
            .last()
            .map_or(0.0, |p| p.x + p.word.width + p.space);
        let left = pen.0 - last * along(text.align);
        let area = rect(left, pen.1 - line.baseline, last, line.height);
        pen.0 = left + last;
        if let Some(link) = &text.link {
            self.push(n, text, area, Kind::Link(link.clone()));
        }
        let kind = Kind::Text(Box::new((lines.text, layout)), 1.0);
        self.push(n, text, area, kind);
    }

    /// What is inside an element: the width it needs, and its height.
    fn inside(&mut self, n: u32, text: &Text, r: Rect, tall: Option<f32>) -> (f32, f32) {
        let mut lines = Lines {
            y: r.y,
            ..Default::default()
        };
        self.children(n, text, text, (r, tall), &mut lines);
        self.finish(text, r, &mut lines);
        (lines.width, lines.y + lines.gap - r.y)
    }

    /// `block` is the box the lines are in, `text` the part of them.
    fn children(
        &mut self,
        n: u32,
        block: &Text,
        text: &Text,
        (r, tall): (Rect, Option<f32>),
        lines: &mut Lines,
    ) {
        let dom = self.dom;
        if text.depth > DEEPEST {
            return;
        }
        for c in dom.children(n) {
            match dom.name(c) {
                "" => {
                    lines.add(c, &dom.node(c).text, text);
                    continue;
                }
                "br" => {
                    let from = lines.text.len();
                    lines.text.push('\n');
                    lines.run(from, text);
                    continue;
                }
                _ => {}
            }
            let (text, frame) = self.style(c, text);
            let looks = (&text, &frame);
            if frame.show == Show::No {
                continue;
            }
            if frame.absolute {
                let at = (r.x, lines.y + lines.gap);
                self.later.push(Later {
                    n: c,
                    text,
                    frame,
                    at,
                });
                continue;
            }
            if frame.show == Show::Inline {
                self.children(c, block, &text, (r, tall), lines);
                continue;
            }
            let [top, right, bottom, left] = frame.margin.map(|m| m.map(|m| m.of(r.w)));
            let sides = left.unwrap_or(0.0) + right.unwrap_or(0.0);
            let (above, below) = (top.unwrap_or(0.0), bottom.unwrap_or(0.0));
            if frame.show == Show::Atom {
                let from = self.things.len();
                let at = (left.unwrap_or(0.0), above);
                let (w, h) = self.element(c, looks, at, (r.w, tall), Some(r.w - sides));
                let all = from..self.things.len();
                // It stands on the line, or its own last line does.
                let picture = frame.clip || matches!(dom.name(c), "img" | "svg");
                let words = self.things[all.clone()].iter().rev().filter(|_| !picture);
                let base = words.filter_map(|t| match &t.kind {
                    Kind::Text(content, scale) if t.layer.1 == text.layer.1 => {
                        let line = content.1.lines.last()?;
                        Some(t.area.y + (line.top + line.baseline) * scale)
                    }
                    _ => None,
                });
                let whole = above + h + below;
                let up = { base }.next().unwrap_or(whole);
                if lines.text.is_empty() {
                    lines.first = c;
                }
                lines.text.push('\u{a0}');
                lines.runs.push(Run {
                    room: Some([w + sides, up, whole - up]),
                    ..Run::new(lines.text.len(), text.style, 0)
                });
                lines.atoms.push(all);
                continue;
            }
            self.finish(block, r, lines);
            let y = lines.y + lines.gap.max(above);
            let from = self.things.len();
            let at = (r.x + left.unwrap_or(0.0), y);
            let (w, h) = self.element(c, looks, at, (r.w, tall), None);
            let free = (r.w - w - sides).max(0.0);
            let by = match (left, right) {
                (None, None) => free / 2.0,
                (None, _) => free,
                _ => 0.0,
            };
            self.shift(from..self.things.len(), at, [1.0, 1.0, by, 0.0]);
            (lines.y, lines.gap) = (y + h, below);
            lines.width = lines.width.max(w + sides);
        }
    }

    /// Lays out the lines collected so far.
    fn finish(&mut self, text: &Text, r: Rect, lines: &mut Lines) {
        let part = along(text.align);
        let atoms = std::mem::take(&mut lines.atoms);
        let (mut words, mut runs) = (
            std::mem::take(&mut lines.text),
            std::mem::take(&mut lines.runs),
        );
        let links = std::mem::take(&mut lines.links);
        words.truncate(words.trim_end_matches(' ').len());
        // A line break at the end of a block shows nothing.
        words.truncate(words.strip_suffix('\n').unwrap_or(&words).len());
        if words.trim_matches([' ', '\n']).is_empty() {
            let breaks = words.matches('\n').count() as f32;
            lines.y += breaks * text.style.size * 1.2;
            return;
        }
        // Moved in by spaces that do not break, or a box by more room for it.
        let space = self.fonts.width(runs[0].style, "\u{a0}").max(1.0);
        let mut spaces = (text.indent / space).round().clamp(0.0, 99.0) as usize;
        if let Some([width, ..]) = &mut runs[0].room {
            let by = text.indent.max(0.0).min(99.0 * space);
            *width += by;
            self.shift(atoms[0].clone(), (0.0, 0.0), [1.0, 1.0, by, 0.0]);
            spaces = 0;
        }
        words.insert_str(0, &"\u{a0}".repeat(spaces));
        let more = spaces * '\u{a0}'.len_utf8();
        runs.iter_mut().for_each(|run| run.to += more);
        let size = text.style.size.max(0.1);
        let line_height = match text.line {
            Some(Ok(times)) => times,
            Some(Err(px)) => px / size,
            None => {
                let (above, below) = self.fonts.metrics(text.style);
                (above + below) / size
            }
        };
        let mut shape = Shape {
            line_height,
            ..Shape::new(1e6)
        };
        let mut layout = self.fonts.layout(&words, &runs, shape);
        if layout.width > r.w && !text.whole || part > 0.0 {
            // Words are not broken, however narrow their box is.
            let pieces = layout.lines.iter().flat_map(|l| &l.pieces);
            let pieces = pieces.filter(|p| runs[p.run as usize].room.is_none());
            let widest = pieces.fold(0.0, |w: f32, p| w.max(p.word.width));
            let least = if text.whole { layout.width } else { widest };
            (shape.width, shape.align) = (r.w.max(least), text.align);
            layout = self.fonts.layout(&words, &runs, shape);
        }
        lines.y += std::mem::take(&mut lines.gap);
        let area = rect(r.x, lines.y, layout.width, layout.height);
        for (from, to, link) in links {
            for [x, y, w, h] in layout.boxes(from + more, (to + more).min(words.len())) {
                let place = rect(area.x + x, area.y + y, w, h);
                self.push(lines.first, text, place, Kind::Link(link.clone()));
            }
        }
        let mut atoms = atoms.into_iter();
        for line in &layout.lines {
            for piece in &line.pieces {
                if let Some([_, up, _]) = runs[piece.run as usize].room
                    && let Some(all) = atoms.next()
                {
                    let y = area.y + line.top + line.baseline - up;
                    self.shift(all, (0.0, 0.0), [1.0, 1.0, area.x + piece.x, y]);
                }
            }
        }
        lines.y += layout.height;
        lines.width = lines.width.max(layout.width);
        let kind = Kind::Text(Box::new((words, layout)), 1.0);
        self.push(lines.first, text, area, kind);
    }
}

/// How much of the free space comes before a line.
fn along(align: Align) -> f32 {
    match align {
        Align::Center => 0.5,
        Align::Right => 1.0,
        _ => 0.0,
    }
}

fn view_box(dom: &Dom, n: u32) -> Option<[f32; 4]> {
    let numbers = dom.attr(n, "viewbox")?.split([' ', ',']);
    let numbers: Vec<f32> = numbers.filter_map(|v| v.parse().ok()).collect();
    numbers.try_into().ok()
}

// --- Fonts of the book ---

/// The hash that fonts in books are disguised with.
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h = [
        0x67452301u32,
        0xefcdab89,
        0x98badcfe,
        0x10325476,
        0xc3d2e1f0,
    ];
    let mut all = data.to_vec();
    all.push(0x80);
    all.resize((all.len() + 8).next_multiple_of(64) - 8, 0);
    all.extend((data.len() as u64 * 8).to_be_bytes());
    for block in all.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (w, b) in w.iter_mut().zip(block.as_chunks::<4>().0) {
            *w = u32::from_be_bytes(*b);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, w) in w.iter().enumerate() {
            let (f, k) = match i / 20 {
                0 => (b & c | !b & d, 0x5a827999u32),
                1 => (b ^ c ^ d, 0x6ed9eba1),
                2 => (b & c | b & d | c & d, 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6),
            };
            let next = a.rotate_left(5).wrapping_add(f).wrapping_add(e);
            let next = next.wrapping_add(k).wrapping_add(*w);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, next);
        }
        for (h, v) in h.iter_mut().zip([a, b, c, d, e]) {
            *h = h.wrapping_add(v);
        }
    }
    let mut out = [0; 20];
    for (out, h) in out.as_chunks_mut::<4>().0.iter_mut().zip(h) {
        *out = h.to_be_bytes();
    }
    out
}

/// A font as it is, or with its start disguised by the book's identifier in
/// one of the two ways there are.
fn plain_font(mut data: Vec<u8>, id: &str) -> Option<Vec<u8>> {
    let known = |data: &[u8]| {
        let kinds: [&[u8]; 4] = [b"\0\x01\0\0", b"OTTO", b"true", b"ttcf"];
        kinds.iter().any(|kind| data.starts_with(kind))
    };
    if known(&data) {
        return Some(data);
    }
    let id: String = id.split_whitespace().collect();
    let digits: Vec<u8> = id
        .rsplit(':')
        .next()?
        .bytes()
        .filter(|b| *b != b'-')
        .collect();
    let pair = |p: &[u8]| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok();
    let short: Option<Vec<u8>> = digits.chunks(2).map(pair).collect();
    // The second way is for books that have a UUID.
    let short = short.filter(|key| key.len() == 16);
    let keys = [
        Some((sha1(id.as_bytes()).to_vec(), 1040)),
        short.map(|key| (key, 1024)),
    ];
    for (key, most) in keys.iter().flatten() {
        let disguise = |data: &mut Vec<u8>| {
            let bytes = data.iter_mut().take(*most).zip(key.iter().cycle());
            bytes.for_each(|(b, k)| *b ^= k);
        };
        disguise(&mut data);
        if known(&data) {
            return Some(data);
        }
        disguise(&mut data);
    }
    None
}

// --- The book ---

/// Pages of other sizes are taken for mistakes.
const SIZES: Range<f32> = 1.0..1e5;

pub struct Fixed {
    book: Arc<Book>,
    fonts: Fonts,
    /// Families the book brings along, and the files behind them.
    families: HashMap<String, u8>,
    loaded: HashSet<String>,
    data: Vec<*mut [u8]>,
    sheets: HashMap<String, Rc<Sheet>>,
    /// The page last laid out: it is drawn, then asked for its text.
    last: Option<(usize, Page)>,
}

impl Drop for Fixed {
    fn drop(&mut self) {
        // The fonts borrow the files.
        self.fonts = Fonts::default();
        for data in self.data.drain(..) {
            drop(unsafe { Box::from_raw(data) });
        }
    }
}

impl Fixed {
    /// `fonts` are the system's; those of the book are added to them.
    pub fn new(book: Arc<Book>, fonts: Fonts) -> Fixed {
        Fixed {
            book,
            fonts,
            families: HashMap::new(),
            loaded: HashSet::new(),
            data: vec![],
            sheets: HashMap::new(),
            last: None,
        }
    }

    fn file(&self, page: usize) -> Result<(String, String)> {
        let file = self.book.outline.files.get(page).context("no such page")?;
        let source = self.book.resource(file)?;
        if image::size(&source).is_ok() {
            // A picture is a page by itself.
            let name = file.rsplit('/').next().unwrap_or(file).replace('%', "%25");
            let page = format!("<body style='margin:0'><img src=\"{name}\"/></body>");
            return Ok((file.clone(), page));
        }
        Ok((file.clone(), book::decode(&source)))
    }

    /// The size a page says it has.
    fn size_of(&self, dom: &Dom, file: &str) -> [f32; 2] {
        let named = |name: &'static str| dom.descendants(0).filter(move |&n| dom.name(n) == name);
        let meta = named("meta").find(|&n| dom.attr(n, "name") == Some("viewport"));
        let content = meta.and_then(|n| dom.attr(n, "content")).unwrap_or("");
        let get = |name: &str| {
            let mut parts = content.split([',', ';']).filter_map(|p| p.split_once('='));
            let part = parts.find(|p| p.0.trim() == name)?.1.trim();
            let part = part.trim_end_matches("px").parse::<f32>().ok();
            part.filter(|v| SIZES.contains(v))
        };
        if let (Some(w), Some(h)) = (get("width"), get("height")) {
            return [w, h];
        }
        if let Some([_, _, w, h]) = named("svg").find_map(|n| view_box(dom, n))
            && SIZES.contains(&w)
            && SIZES.contains(&h)
        {
            return [w, h];
        }
        let image = named("img").find_map(|n| {
            let path = book::join(file, dom.attr(n, "src")?).0;
            image::size(&self.book.resource(&path).ok()?).ok()
        });
        image.map_or([600.0, 800.0], |(w, h)| [w as f32, h as f32])
    }

    /// Brings in the fonts of a style sheet.
    fn load_fonts(&mut self, sheet: &Sheet) {
        for font in &sheet.fonts {
            let get = |name: &str| font.parts.iter().find(|p| p.0 == name).map(|p| &*p.1);
            let (Some(name), Some(src)) = (get("font-family"), get("src")) else {
                continue;
            };
            let name = name.trim_matches(['"', '\'']).to_lowercase();
            let look = |name: &str| get(name).unwrap_or("").to_lowercase();
            let weight = look("font-weight");
            let bold = weight == "bold" || weight.parse().is_ok_and(|w: f32| w > 550.0);
            let italic = matches!(&*look("font-style"), "italic" | "oblique");
            for address in cut(src, |c| c == ',').filter_map(url) {
                let path = book::join(&font.base, address).0;
                if !self.loaded.insert(format!("{name} {bold} {italic} {path}")) {
                    break;
                }
                let data = self.book.resource(&path).ok();
                let id = &self.book.outline.id;
                let Some(data) = data.and_then(|d| plain_font(d, id)) else {
                    continue;
                };
                let next = self.families.len() as u8;
                if next > 40 {
                    return;
                }
                let own = self.families.get(&name).copied();
                let family = own.unwrap_or(crate::ui::text::OWN + next);
                let data = Box::into_raw(data.into_boxed_slice());
                self.data.push(data);
                if self.fonts.install(family, bold, italic, unsafe { &*data }) {
                    self.families.insert(name.clone(), family);
                    break;
                }
            }
        }
    }

    fn page(&mut self, page: usize) -> Result<&Page> {
        if self.last.as_ref().is_none_or(|l| l.0 != page) {
            let (file, source) = self.file(page)?;
            let dom = &dom::parse_xml(&source);
            let mut sheets = vec![];
            for n in dom.descendants(0) {
                let sheet = match dom.name(n) {
                    "style" => {
                        let mut sheet = Sheet::default();
                        sheet.read(&dom.text(n), &file);
                        Rc::new(sheet)
                    }
                    "link" if dom.attr(n, "rel").is_some_and(|r| r == "stylesheet") => {
                        let path = book::join(&file, dom.attr(n, "href").unwrap_or("")).0;
                        let read = || {
                            let mut sheet = Sheet::default();
                            let css = self.book.resource(&path).unwrap_or_default();
                            sheet.read(&book::decode(&css), &path);
                            Rc::new(sheet)
                        };
                        let known = self.sheets.get(&path).cloned();
                        let sheet = known.unwrap_or_else(read);
                        self.sheets.insert(path, sheet.clone());
                        sheet
                    }
                    _ => continue,
                };
                self.load_fonts(&sheet);
                sheets.push(sheet);
            }
            let size = self.size_of(dom, &file);
            // Sizes are worked out far finer than a pixel.
            self.fonts.scale = 64.0;
            let mut flow = Flow {
                dom,
                book: &self.book,
                file: &file,
                sheets: &sheets,
                families: &self.families,
                fonts: &mut self.fonts,
                view: size,
                things: vec![],
                later: vec![],
                measuring: false,
            };
            let text = Text {
                style: Style {
                    family: SERIF,
                    ..Style::new(16.0)
                },
                color: 0xff000000,
                line: None,
                align: Align::Left,
                indent: 0.0,
                kept: false,
                whole: false,
                hidden: false,
                underline: false,
                strike: false,
                upper: false,
                rise: 0.0,
                opacity: 1.0,
                link: None,
                layer: (0, false),
                depth: 0,
            };
            let all = rect(0.0, 0.0, size[0], size[1]);
            flow.inside(0, &text, all, Some(size[1]));
            flow.place(all);
            let mut things = flow.things;
            things.sort_by_key(|t| t.layer);
            self.last = Some((page, Page { size, things }));
        }
        Ok(&self.last.as_ref().context("no page")?.1)
    }

    fn lines(&mut self, page: usize) -> Result<Vec<Line>> {
        let mut found = vec![];
        for thing in &self.page(page)?.things {
            let Kind::Text(content, scale) = &thing.kind else {
                continue;
            };
            let (text, layout) = &**content;
            for l in &layout.lines {
                let part = &text[l.from..l.to];
                let blank = |c: char| c.is_whitespace();
                let shown = part.trim_start_matches(blank);
                let from = l.from + part.len() - shown.len();
                let shown = shown.trim_end_matches(blank);
                let Some(last) = l.pieces.last().filter(|_| !shown.is_empty()) else {
                    continue;
                };
                let x = |x: f32| thing.area.x + x * scale;
                let letters = shown.char_indices().map(|c| layout.cursor(from + c.0).0);
                let end = last.x + last.word.width;
                let edges: Vec<f32> = letters.chain([end]).map(x).collect();
                let top = thing.area.y + l.top * scale;
                let line = Line {
                    rect: [edges[0], top, x(end), top + l.height * scale],
                    text: shown.to_string(),
                    edges,
                };
                found.push((thing.layer.2, line));
            }
        }
        // In the order of the file, whatever lies on top.
        found.sort_by_key(|f| f.0);
        Ok(found.into_iter().map(|f| f.1).collect())
    }
}

impl Paper for Fixed {
    fn size(&mut self, page: usize) -> Result<[f32; 2]> {
        let (file, source) = self.file(page)?;
        Ok(self.size_of(&dom::parse_xml(&source), &file))
    }

    fn draw(&mut self, page: usize, look: Look) -> Result<Picture> {
        self.page(page)?;
        let (_, page) = self.last.as_ref().context("no page")?;
        let (width, height) = look.size;
        let scale = width as f32 / page.size[0];
        let mut canvas = Canvas::default();
        canvas.resize(width as i32, height as i32, scale);
        self.fonts.scale = scale;
        for Thing {
            area, clip, kind, ..
        } in &page.things
        {
            match kind {
                Kind::Fill(color) => canvas.fill(*area, *clip, 0.0, *color),
                Kind::Picture(path, fill, opacity) => {
                    let read = || {
                        let bytes = self.book.resource(path)?;
                        let place = inner(*area, *fill, &bytes)?;
                        let side = |from: f32, len: f32| {
                            ((from + len) * scale).round() - (from * scale).round()
                        };
                        let (w, h) = (side(place.x, place.w), side(place.y, place.h));
                        if ![w, h, w * h].iter().all(|v| (1.0..64e6).contains(v)) {
                            anyhow::bail!("nothing to see");
                        }
                        let fit = Fit::Exact(w as usize, h as usize);
                        Ok((place, image::decode(&bytes, fit)?))
                    };
                    let Ok((place, mut picture)) = read() else {
                        continue;
                    };
                    if *opacity < 1.0 {
                        for p in &mut picture.pixels {
                            let alpha = ((*p >> 24) as f32 * opacity) as u32;
                            *p = *p & 0xffffff | alpha << 24;
                        }
                        picture.opaque = false;
                    }
                    canvas.picture(place, clip.common(area), 0.0, &Arc::new(picture));
                }
                Kind::Text(content, k) => {
                    let layout = &content.1;
                    for line in &layout.lines {
                        for piece in &line.pieces {
                            let run = &layout.runs[piece.run as usize];
                            let (x, size) = (area.x + piece.x * k, run.style.size * k);
                            if size * scale > 8e3 {
                                continue;
                            }
                            let y = area.y + (line.top + line.baseline - run.rise) * k;
                            let mut under = |y: f32| {
                                let w = (piece.word.width + piece.space) * k;
                                let line = rect(x, y, w, (size / 16.0).max(1.0 / scale));
                                canvas.fill(line, *clip, 0.0, run.color);
                            };
                            if run.underline {
                                under(y + size * 0.1);
                            }
                            if run.strike {
                                under(y - size * 0.3);
                            }
                            let word = match *k == 1.0 {
                                true => piece.word.clone(),
                                false => {
                                    let part = piece.from as usize..piece.to as usize;
                                    let style = Style { size, ..run.style };
                                    self.fonts.word(
                                        style,
                                        &content.0[part],
                                        piece.word.right_to_left,
                                    )
                                }
                            };
                            canvas.word(&word, size, run.color, x, y, *clip);
                        }
                    }
                }
                Kind::Link(_) => {}
            }
        }
        let mut pixels = vec![0xffffffff; width * height];
        canvas.paint(&mut self.fonts, &mut pixels, width, 0);
        if let Some((paper, ink)) = look.colors {
            for p in &mut pixels {
                let part = |at: u32| {
                    let get = |v: u32| v >> at & 0xff;
                    ((get(ink) * (255 - get(*p)) + get(paper) * get(*p)) / 255) << at
                };
                *p = part(16) | part(8) | part(0);
            }
        }
        Ok(Picture {
            width,
            height,
            pixels,
            opaque: true,
        })
    }

    fn text(&mut self, page: usize) -> Result<(Vec<Line>, Vec<Link>)> {
        let lines = self.lines(page)?;
        let file = self.file(page)?.0;
        let book = self.book.clone();
        let files = &book.outline.files;
        let links = self.page(page)?.things.iter().filter_map(|thing| {
            let Kind::Link(href) = &thing.kind else {
                return None;
            };
            let a = thing.area;
            let outside = book::external(href);
            let target = (!outside).then(|| book::join(&file, href).0);
            Some(Link {
                rect: [a.x, a.y, a.right(), a.bottom()],
                page: target.and_then(|t| files.iter().position(|f| *f == t)),
                url: href.to_string(),
            })
        });
        Ok((lines, links.collect()))
    }

    fn search(&mut self, q: &str, from: usize, to: usize) -> Result<Vec<(usize, Area)>> {
        let lower = |c: char| c.to_lowercase().next().unwrap_or(c);
        let q: Vec<char> = q.chars().map(lower).collect();
        let mut hits = vec![];
        for page in from..to {
            let lines = self.lines(page)?;
            // All letters of the page, and where each is.
            let mut all: Vec<(char, usize, usize)> = vec![];
            for (l, line) in lines.iter().enumerate() {
                let before = l.checked_sub(1).map(|l| lines[l].rect);
                let joined = before.is_some_and(|b| {
                    let tall = line.rect[3] - line.rect[1];
                    (b[1] - line.rect[1]).abs() < tall * 0.2
                        && (b[2] - line.rect[0]).abs() < tall * 0.1
                });
                if !joined && l > 0 {
                    all.push((' ', l, 0));
                }
                let letters = line.text.chars().enumerate();
                all.extend(letters.map(|(i, c)| (lower(c), l, i)));
            }
            let found = all.windows(q.len().max(1)).filter(|w| {
                let mut both = w.iter().zip(&q);
                !q.is_empty() && both.all(|(a, b)| a.0 == *b || a.0.is_whitespace() && *b == ' ')
            });
            for part in found.take(200) {
                for letters in part.chunk_by(|a, b| a.1 == b.1) {
                    let (first, last) = (letters[0], letters[letters.len() - 1]);
                    let line = &lines[first.1];
                    let (left, right) = (line.edges[first.2], line.edges[last.2 + 1]);
                    let area = [left, line.rect[1], right, line.rect[3]];
                    hits.push((page, area));
                }
            }
        }
        Ok(hits)
    }
}

/// The part of `area` a picture covers.
fn inner(area: Rect, fill: Fill, bytes: &[u8]) -> Result<Rect> {
    if fill == Fill::Stretch {
        return Ok(area);
    }
    let (w, h) = image::size(bytes)?;
    let (w, h) = (w as f32, h as f32);
    if fill == Fill::Natural {
        return Ok(rect(area.x, area.y, w, h));
    }
    let (x, y) = (area.w / w, area.h / h);
    let scale = if fill == Fill::Cover {
        x.max(y)
    } else {
        x.min(y)
    };
    Ok(area.center(w * scale, h * scale))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_rules_by_weight() {
        let html = "<body><div id='a' class='x y'><p class='note'>t</p></div></body>";
        let dom = dom::parse_xml(html);
        let p = dom.find(0, "p").unwrap();
        let fit = |s| selector(s).map(|(steps, weight)| (fits(&dom, p, &steps), weight));
        assert_eq!(fit("div.x.y > p.note"), Some((true, 0x302)));
        assert_eq!(fit("#a p"), Some((true, 0x10001)));
        assert_eq!(fit("body > p"), Some((false, 2)));
        assert_eq!(fit("p:hover"), None);
        let mut sheet = Sheet::default();
        let css = "@import 'x'; a, b { c: url(d;e); f: g !important } @media print { p { h: i } }";
        sheet.read(css, "");
        assert_eq!(sheet.rules.len(), 2);
        let part = |a: &str, b: &str, c| (a.to_string(), b.to_string(), c);
        let parts = [part("c", "url(d;e)", false), part("f", "g", true)];
        assert_eq!(sheet.rules[0].set.parts, parts);
    }

    #[test]
    fn reads_values() {
        assert_eq!(len("1.5em", 20.0, [0.0; 2]), Some(Len::Px(30.0)));
        assert_eq!(len("50%", 20.0, [0.0; 2]), Some(Len::Part(0.5)));
        assert_eq!(len("auto", 20.0, [0.0; 2]), None);
        assert_eq!(color("#fa0"), Some(0xffffaa00));
        assert_eq!(color("rgba(255, 0, 0, .5)"), Some(0x80ff0000));
        let (t, _) = transform("translate(10px, 5px) scale(0.5)", 1.0, [0.0; 2]).unwrap();
        assert_eq!(t, [0.5, 0.5, 10.0, 5.0]);
        let hash = [0xa9, 0x99, 0x3e, 0x36, 0x47, 0x06, 0x81, 0x6a];
        assert_eq!(sha1(b"abc")[..8], hash);
    }

    #[test]
    fn puts_text_in_its_place() {
        let dir = std::env::temp_dir().join(format!("brenreader-fixed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let css = ".at { position: absolute; left: 50%; top: 40px; margin: 0; line-height: 20px }";
        std::fs::write(dir.join("a.css"), css).unwrap();
        let html = "<html><head><meta name='viewport' content='width=400, height=600'/>\
            <link rel='stylesheet' href='a.css'/></head><body><p class='at'>Hello <b>world</b></p>\
            <div style='position:absolute;transform:scale(.5);transform-origin:0 0;left:10px;top:9px'>\
            <a href='page.xhtml' style='position:absolute;left:20px;top:0'>small</a></div>\
            </body></html>";
        std::fs::write(dir.join("page.xhtml"), html).unwrap();
        let mut book = book::load(&dir.join("page.xhtml")).unwrap().0;
        book.outline.files = vec!["page.xhtml".into()];
        let mut fixed = Fixed::new(Arc::new(book), Fonts::default());
        assert_eq!(fixed.size(0).unwrap(), [400.0, 600.0]);
        let (lines, links) = fixed.text(0).unwrap();
        assert_eq!(lines[0].text, "Hello world");
        assert_eq!(lines[0].rect[..2], [200.0, 40.0]);
        assert_eq!(lines[0].rect[3], 60.0);
        assert_eq!((&*lines[1].text, lines[1].rect[0]), ("small", 20.0));
        assert_eq!((links.len(), links[0].page), (1, Some(0)));
        assert_eq!(fixed.search("O WOR", 0, 1).unwrap().len(), 1);
        let look = Look {
            size: (400, 600),
            colors: Some((0x101010, 0xeeeeee)),
        };
        let picture = fixed.draw(0, look).unwrap();
        assert_eq!(picture.pixels[0], 0x101010);
        assert!(picture.pixels.iter().any(|p| p & 0xff > 0xc0));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
