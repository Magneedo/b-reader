//! XPath 1.0 over a parsed page: the language in which feeds made out of pages
//! say where their articles are.

use std::cell::Cell;
use std::collections::HashMap;

use anyhow::{Context, Result, bail, ensure};

use crate::dom::{Dom, NONE};
use crate::util::squeeze;

/// Nodes that one page may cost altogether: enough for any real one.
const STEPS: usize = 50_000_000;
const DEEPEST: usize = 24;
/// Letters of one path, and signs like "or" in it: each is a step deeper.
const LONGEST: usize = 20_000;
const SIGNS_IN_ALL: usize = 300;

/// Something in the page and 0, or the number of one of its attributes from 1.
pub type At = (u32, u32);

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Nodes(Vec<At>),
    Text(String),
    Number(f64),
    Truth(bool),
}

#[derive(Clone, Copy, PartialEq)]
enum Axis {
    Itself,
    Child,
    Parent,
    /// With the element itself or without.
    Below(bool),
    Above(bool),
    NextSiblings,
    LastSiblings,
    After,
    Before,
    Attribute,
}

enum Kind {
    Node,
    Text,
    /// Also "*" and "media:*".
    Name(String),
    /// Comments and the like, which the page's tree leaves out.
    Nothing,
}

pub struct Step {
    axis: Axis,
    kind: Kind,
    only: Vec<Expr>,
}

pub enum Expr {
    /// From the document, a value, or the element at hand.
    Path(bool, Option<Box<Expr>>, Vec<Step>),
    Only(Box<Expr>, Vec<Expr>),
    Two(&'static str, Box<Expr>, Box<Expr>),
    Minus(Box<Expr>),
    Call(&'static str, Vec<Expr>),
    Text(String),
    Number(f64),
}

/// Weakest first.
const SIGNS: [&[&str]; 7] =
    [&["or"], &["and"], &["=", "!="], &["<=", ">=", "<", ">"], &["+", "-"], &["*", "div", "mod"], &["|"]];

/// With the fewest and the most arguments.
const CALLS: [(&str, usize, usize); 27] = [
    ("last", 0, 0),
    ("position", 0, 0),
    ("count", 1, 1),
    ("id", 1, 1),
    ("local-name", 0, 1),
    ("namespace-uri", 0, 1),
    ("name", 0, 1),
    ("string", 0, 1),
    ("concat", 2, 99),
    ("starts-with", 2, 2),
    ("contains", 2, 2),
    ("substring-before", 2, 2),
    ("substring-after", 2, 2),
    ("substring", 2, 3),
    ("string-length", 0, 1),
    ("normalize-space", 0, 1),
    ("translate", 3, 3),
    ("boolean", 1, 1),
    ("not", 1, 1),
    ("true", 0, 0),
    ("false", 0, 0),
    ("lang", 1, 1),
    ("number", 0, 1),
    ("sum", 1, 1),
    ("floor", 1, 1),
    ("ceiling", 1, 1),
    ("round", 1, 1),
];

struct Reader<'a> {
    rest: &'a str,
    depth: usize,
    signs: usize,
}

pub fn read(text: &str) -> Result<Expr> {
    ensure!(text.len() <= LONGEST, "a path is too long");
    let mut from = Reader { rest: text, depth: 0, signs: 0 };
    let expr = from.two(0)?;
    ensure!(from.rest.trim().is_empty(), "odd place in a path: {:?}", from.rest.trim());
    Ok(expr)
}

fn in_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || "-_.".contains(c) || c >= '\u{80}'
}

impl<'a> Reader<'a> {
    /// Takes a sign or a whole word if it comes next.
    fn takes(&mut self, sign: &str) -> bool {
        let rest = self.rest.trim_start();
        let after = rest.strip_prefix(sign);
        let word = sign.starts_with(|c: char| c.is_ascii_alphabetic());
        let after = after.filter(|a| !word || !a.starts_with(in_name));
        self.rest = after.unwrap_or(rest);
        after.is_some()
    }

    fn need(&mut self, sign: &str) -> Result<()> {
        ensure!(self.takes(sign), "a path lacks {sign}");
        Ok(())
    }

    fn word(&mut self) -> Result<&'a str> {
        self.rest = self.rest.trim_start();
        let end = self.rest.find(|c| !in_name(c)).unwrap_or(self.rest.len());
        let (word, rest) = self.rest.split_at(end);
        ensure!(word.starts_with(|c: char| in_name(c) && !"-.0123456789".contains(c)), "a path lacks a name");
        self.rest = rest;
        Ok(word)
    }

    fn two(&mut self, level: usize) -> Result<Expr> {
        let Some(signs) = SIGNS.get(level) else {
            return self.path();
        };
        if level == SIGNS.len() - 1 && self.takes("-") {
            self.depth += 1;
            ensure!(self.depth < DEEPEST, "a path is too deep");
            let inside = self.two(level)?;
            self.depth -= 1;
            return Ok(Expr::Minus(inside.into()));
        }
        let mut left = self.two(level + 1)?;
        while let Some(sign) = signs.iter().find(|s| self.takes(s)) {
            self.signs += 1;
            ensure!(self.signs < SIGNS_IN_ALL, "a path is too long");
            left = Expr::Two(sign, left.into(), self.two(level + 1)?.into());
        }
        Ok(left)
    }

    fn path(&mut self) -> Result<Expr> {
        let first = self.first()?;
        let mut steps = vec![];
        let start = self.rest.trim_start();
        let root = first.is_none() && start.starts_with('/');
        if first.is_none() && !root {
            steps.push(self.step()?);
        }
        loop {
            if self.takes("//") {
                steps.push(Step { axis: Axis::Below(true), kind: Kind::Node, only: vec![] });
            } else if !self.takes("/") {
                break;
            } else if root && steps.is_empty() {
                // "/" alone is the document.
                let next = self.rest.trim_start().chars().next();
                if next.is_none_or(|c| !in_name(c) && !"@*.".contains(c)) {
                    break;
                }
            }
            steps.push(self.step()?);
        }
        Ok(match first {
            Some(first) if steps.is_empty() => first,
            first => Expr::Path(root, first.map(Box::new), steps),
        })
    }

    /// A value to start from, with its conditions.
    fn first(&mut self) -> Result<Option<Expr>> {
        let rest = self.rest.trim_start();
        let c = rest.chars().next().context("a path ends too early")?;
        let number = c.is_ascii_digit() || c == '.' && rest[1..].starts_with(|c: char| c.is_ascii_digit());
        let expr = if number {
            let end = rest.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(rest.len());
            self.rest = &rest[end..];
            Expr::Number(rest[..end].parse()?)
        } else if c == '"' || c == '\'' {
            let (text, after) = rest[1..].split_once(c).context("a path lacks a quote")?;
            self.rest = after;
            Expr::Text(text.to_string())
        } else if self.takes("(") {
            let inside = self.inside()?;
            self.need(")")?;
            inside
        } else {
            let end = rest.find(|c| !in_name(c)).unwrap_or(rest.len());
            let (name, after) = rest.split_at(end);
            let kind = matches!(name, "node" | "text" | "comment" | "processing-instruction");
            if name.is_empty() || kind || !after.trim_start().starts_with('(') {
                return Ok(None);
            }
            let call = CALLS.iter().find(|c| c.0 == name).with_context(|| format!("no function {name}()"))?;
            self.rest = after;
            self.need("(")?;
            let mut args = vec![];
            if !self.takes(")") {
                args.push(self.inside()?);
                while self.takes(",") {
                    args.push(self.inside()?);
                }
                self.need(")")?;
            }
            ensure!((call.1..=call.2).contains(&args.len()), "{name}() has too few or too many arguments");
            Expr::Call(call.0, args)
        };
        let only = self.only()?;
        Ok(Some(if only.is_empty() { expr } else { Expr::Only(expr.into(), only) }))
    }

    fn inside(&mut self) -> Result<Expr> {
        self.depth += 1;
        ensure!(self.depth < DEEPEST, "a path is too deep");
        let expr = self.two(0)?;
        self.depth -= 1;
        Ok(expr)
    }

    fn only(&mut self) -> Result<Vec<Expr>> {
        let mut all = vec![];
        while self.takes("[") {
            all.push(self.inside()?);
            self.need("]")?;
        }
        Ok(all)
    }

    fn step(&mut self) -> Result<Step> {
        for (sign, axis) in [("..", Axis::Parent), (".", Axis::Itself)] {
            if self.takes(sign) {
                return Ok(Step { axis, kind: Kind::Node, only: self.only()? });
            }
        }
        let mut axis = if self.takes("@") { Axis::Attribute } else { Axis::Child };
        if let Some((name, after)) = self.rest.split_once("::")
            && name.trim().chars().all(in_name)
        {
            axis = match name.trim() {
                "self" => Axis::Itself,
                "child" => Axis::Child,
                "parent" => Axis::Parent,
                "descendant" => Axis::Below(false),
                "descendant-or-self" => Axis::Below(true),
                "ancestor" => Axis::Above(false),
                "ancestor-or-self" => Axis::Above(true),
                "following-sibling" => Axis::NextSiblings,
                "preceding-sibling" => Axis::LastSiblings,
                "following" => Axis::After,
                "preceding" => Axis::Before,
                "attribute" => Axis::Attribute,
                name => bail!("a path has an unknown axis {name}"),
            };
            self.rest = after;
        }
        let kind = if self.takes("*") {
            Kind::Name("*".into())
        } else {
            let name = self.word()?;
            if self.takes("(") {
                let quoted = self.rest.trim_start().starts_with(['"', '\'']);
                let kind = match name {
                    "node" => Kind::Node,
                    "text" => Kind::Text,
                    "comment" => Kind::Nothing,
                    "processing-instruction" => {
                        if quoted {
                            self.first()?;
                        }
                        Kind::Nothing
                    }
                    _ => bail!("odd place in a path: {name}()"),
                };
                self.need(")")?;
                kind
            } else if self.rest.starts_with(':') && self.takes(":") {
                let after = if self.takes("*") { "*" } else { self.word()? };
                Kind::Name(format!("{name}:{after}"))
            } else {
                Kind::Name(name.into())
            }
        };
        Ok(Step { axis, kind, only: self.only()? })
    }
}

pub struct Page<'a> {
    pub dom: &'a Dom<'a>,
    /// Where each node stands in the document.
    rank: Vec<u32>,
    left: Cell<usize>,
}

/// What an expression is asked about: a node, its position and how many.
type Now = (At, usize, usize);

impl<'a> Page<'a> {
    pub fn new(dom: &'a Dom<'a>) -> Page<'a> {
        let mut rank = vec![0; dom.nodes.len()];
        for (n, i) in dom.descendants(0).enumerate() {
            rank[i as usize] = n as u32 + 1;
        }
        Page { dom, rank, left: Cell::new(STEPS) }
    }

    pub fn ask(&self, expr: &Expr, from: At) -> Result<Value> {
        self.value(expr, (from, 1, 1))
    }

    /// The answer as one line of text.
    pub fn line(&self, expr: &Expr, from: At) -> Result<String> {
        Ok(squeeze(&self.text(&self.ask(expr, from)?)?))
    }

    pub fn said(&self, at: At) -> Result<String> {
        let text = match at.1 {
            0 => self.dom.text(at.0),
            n => self.dom.attrs(at.0)[n as usize - 1].1.to_string(),
        };
        self.work(text.len() / 8)?;
        Ok(text)
    }

    fn work(&self, steps: usize) -> Result<()> {
        self.left.set(self.left.get().saturating_sub(steps + 1));
        ensure!(self.left.get() > 0, "a path takes too long on this page");
        Ok(())
    }

    fn text(&self, value: &Value) -> Result<String> {
        Ok(match value {
            Value::Nodes(all) => all.first().map_or(Ok(String::new()), |at| self.said(*at))?,
            Value::Text(text) => text.clone(),
            Value::Truth(truth) => truth.to_string(),
            Value::Number(n) if n.is_infinite() => if *n > 0.0 { "Infinity" } else { "-Infinity" }.into(),
            Value::Number(n) => if *n == 0.0 { 0.0 } else { *n }.to_string(),
        })
    }

    fn number(&self, value: &Value) -> Result<f64> {
        Ok(match value {
            Value::Number(n) => *n,
            Value::Truth(truth) => *truth as i32 as f64,
            _ => number(&self.text(value)?),
        })
    }

    fn sort(&self, all: &mut Vec<At>) {
        all.sort_unstable_by_key(|at| (self.rank[at.0 as usize], at.1));
        all.dedup();
    }

    fn value(&self, expr: &Expr, now: Now) -> Result<Value> {
        self.work(0)?;
        Ok(match expr {
            Expr::Text(text) => Value::Text(text.clone()),
            Expr::Number(n) => Value::Number(*n),
            Expr::Minus(inside) => Value::Number(-self.number(&self.value(inside, now)?)?),
            Expr::Two(sign, a, b) => self.two(sign, a, b, now)?,
            Expr::Call(name, args) => self.call(name, args, now)?,
            Expr::Only(inside, only) => {
                let mut all = nodes(self.value(inside, now)?)?;
                for test in only {
                    all = self.filter(all, test)?;
                }
                Value::Nodes(all)
            }
            Expr::Path(root, first, steps) => {
                let mut all = match first {
                    _ if *root => vec![(0, 0)],
                    Some(first) => nodes(self.value(first, now)?)?,
                    None => vec![now.0],
                };
                for step in steps {
                    let mut next = vec![];
                    for from in &all {
                        let mut found = self.walk(*from, step)?;
                        for test in &step.only {
                            found = self.filter(found, test)?;
                        }
                        next.append(&mut found);
                    }
                    self.sort(&mut next);
                    all = next;
                }
                Value::Nodes(all)
            }
        })
    }

    fn filter(&self, all: Vec<At>, test: &Expr) -> Result<Vec<At>> {
        let mut out = vec![];
        for (n, at) in all.iter().enumerate() {
            let fits = match self.value(test, (*at, n + 1, all.len()))? {
                Value::Number(wanted) => wanted == n as f64 + 1.0,
                other => truth(&other),
            };
            if fits {
                out.push(*at);
            }
        }
        Ok(out)
    }

    /// What fits a step from one node, the nearest first.
    fn walk(&self, from: At, step: &Step) -> Result<Vec<At>> {
        let dom = self.dom;
        let (i, attr) = from;
        let mut out = vec![];
        let mut add = |at: At| {
            let name = match at.1 {
                0 => dom.name(at.0),
                n => &*dom.attrs(at.0)[n as usize - 1].0,
            };
            let fits = match &step.kind {
                Kind::Node => true,
                Kind::Text => name.is_empty() && at.0 != 0,
                Kind::Nothing => false,
                Kind::Name(wanted) => {
                    let space = wanted.strip_suffix('*').filter(|_| !name.is_empty());
                    space.map_or(wanted == name, |s| name.starts_with(s))
                }
            };
            if fits {
                out.push(at);
            }
            self.work(0)
        };
        let up = |at: At| if at.1 > 0 { at.0 } else { dom.node(at.0).parent };
        match step.axis {
            Axis::Itself => add(from)?,
            Axis::Attribute if attr == 0 => {
                for (n, (name, _)) in dom.attrs(i).iter().enumerate() {
                    if name != "xmlns" && !name.starts_with("xmlns:") {
                        add((i, n as u32 + 1))?;
                    }
                }
            }
            Axis::Parent if up(from) != NONE => add((up(from), 0))?,
            Axis::Above(own) => {
                if own {
                    add(from)?;
                }
                let mut at = up(from);
                while at != NONE {
                    add((at, 0))?;
                    at = dom.node(at).parent;
                }
            }
            Axis::Below(own) => {
                if own {
                    add(from)?;
                }
                if attr == 0 {
                    dom.descendants(i).try_for_each(|at| add((at, 0)))?;
                }
            }
            Axis::Child if attr == 0 => dom.children(i).try_for_each(|at| add((at, 0)))?,
            Axis::NextSiblings | Axis::LastSiblings if attr == 0 => {
                let side = |i: u32| match step.axis {
                    Axis::NextSiblings => dom.node(i).next,
                    _ => dom.node(i).prev,
                };
                let mut at = side(i);
                while at != NONE {
                    add((at, 0))?;
                    at = side(at);
                }
            }
            Axis::After => {
                let mut at = dom.following(i, 0, attr > 0);
                while let Some(next) = at {
                    add((next, 0))?;
                    at = dom.following(next, 0, true);
                }
            }
            Axis::Before => {
                let mut above = i;
                let mut before = vec![];
                while above != NONE {
                    let mut at = dom.node(above).prev;
                    while at != NONE {
                        let first = before.len();
                        before.push(at);
                        before.extend(dom.descendants(at));
                        self.work(before.len() - first)?;
                        before[first..].reverse();
                        at = dom.node(at).prev;
                    }
                    above = dom.node(above).parent;
                }
                before.into_iter().try_for_each(|at| add((at, 0)))?;
            }
            _ => {}
        }
        Ok(out)
    }

    fn two(&self, sign: &str, a: &Expr, b: &Expr, now: Now) -> Result<Value> {
        let left = self.value(a, now)?;
        if sign == "or" && truth(&left) || sign == "and" && !truth(&left) {
            return Ok(Value::Truth(sign == "or"));
        }
        let right = self.value(b, now)?;
        let count = |f: fn(f64, f64) -> f64| -> Result<Value> {
            Ok(Value::Number(f(self.number(&left)?, self.number(&right)?)))
        };
        Ok(match sign {
            "or" | "and" => Value::Truth(truth(&right)),
            "+" => count(|a, b| a + b)?,
            "-" => count(|a, b| a - b)?,
            "*" => count(|a, b| a * b)?,
            "div" => count(|a, b| a / b)?,
            "mod" => count(|a, b| a % b)?,
            "|" => {
                let mut all = nodes(left)?;
                all.append(&mut nodes(right)?);
                self.sort(&mut all);
                Value::Nodes(all)
            }
            _ => Value::Truth(self.compare(sign, left, right)?),
        })
    }

    /// A set of nodes compares like any one of them.
    fn compare(&self, sign: &str, a: Value, b: Value) -> Result<bool> {
        let each = |value: Value, other: &Value| -> Result<Vec<Value>> {
            Ok(match value {
                Value::Nodes(all) if !matches!(other, Value::Truth(_)) => {
                    all.into_iter().map(|at| Ok(Value::Text(self.said(at)?))).collect::<Result<_>>()?
                }
                other => vec![other],
            })
        };
        let (left, right) = (each(a.clone(), &b)?, each(b, &a)?);
        let order = |a: f64, b: f64| match sign {
            "<" => a < b,
            ">" => a > b,
            "<=" => a <= b,
            _ => a >= b,
        };
        for a in &left {
            for b in &right {
                self.work(0)?;
                let same = |same: bool| same == (sign == "=");
                if match (a, b) {
                    _ if !matches!(sign, "=" | "!=") => order(self.number(a)?, self.number(b)?),
                    (Value::Truth(_), _) | (_, Value::Truth(_)) => same(truth(a) == truth(b)),
                    (Value::Number(_), _) | (_, Value::Number(_)) => same(self.number(a)? == self.number(b)?),
                    _ => same(self.text(a)? == self.text(b)?),
                } {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn call(&self, name: &str, args: &[Expr], now: Now) -> Result<Value> {
        let dom = self.dom;
        let value = |n: usize| match args.get(n) {
            Some(arg) => self.value(arg, now),
            None => Ok(Value::Nodes(vec![now.0])),
        };
        let text = |n: usize| self.text(&value(n)?);
        let count = |n: usize| self.number(&value(n)?);
        // The whole name of the first node.
        let called = || -> Result<(u32, String)> {
            let all = nodes(value(0)?)?;
            Ok(all.first().map_or((0, String::new()), |at| match at.1 {
                0 => (at.0, dom.name(at.0).to_string()),
                n => (at.0, dom.attrs(at.0)[n as usize - 1].0.to_string()),
            }))
        };
        let above =
            |i: u32| std::iter::successors(Some(i), |i| Some(dom.node(*i).parent)).take_while(|i| *i != NONE);
        Ok(match name {
            "last" => Value::Number(now.2 as f64),
            "position" => Value::Number(now.1 as f64),
            "count" => Value::Number(nodes(value(0)?)?.len() as f64),
            "id" => {
                let wanted = match value(0)? {
                    Value::Nodes(all) => {
                        all.into_iter().map(|at| self.said(at)).collect::<Result<Vec<_>>>()?.join(" ")
                    }
                    other => self.text(&other)?,
                };
                let wanted: Vec<&str> = wanted.split_ascii_whitespace().collect();
                self.work(dom.nodes.len())?;
                let has = |i: &u32| dom.attr(*i, "id").is_some_and(|id| wanted.contains(&id));
                Value::Nodes(dom.descendants(0).filter(has).map(|i| (i, 0)).collect())
            }
            "name" => Value::Text(called()?.1),
            "local-name" => {
                let name = called()?.1;
                Value::Text(name.split_once(':').map_or(&*name, |n| n.1).to_string())
            }
            "namespace-uri" => {
                let (i, name) = called()?;
                let said = name.split_once(':').map_or("xmlns".to_string(), |n| format!("xmlns:{}", n.0));
                let found = above(i).find_map(|i| dom.attr(i, &said));
                Value::Text(found.filter(|_| !name.is_empty()).unwrap_or("").to_string())
            }
            "string" => Value::Text(text(0)?),
            "concat" => Value::Text((0..args.len()).map(text).collect::<Result<_>>()?),
            "starts-with" => Value::Truth(text(0)?.starts_with(&text(1)?)),
            "contains" => Value::Truth(text(0)?.contains(&text(1)?)),
            "substring-before" => {
                Value::Text(text(0)?.split_once(&text(1)?).map_or(String::new(), |t| t.0.to_string()))
            }
            "substring-after" => {
                Value::Text(text(0)?.split_once(&text(1)?).map_or(String::new(), |t| t.1.to_string()))
            }
            "substring" => {
                let from = round(count(1)?);
                let to = if args.len() > 2 { from + round(count(2)?) } else { f64::INFINITY };
                let within = |n: usize| (n as f64 + 1.0) >= from && (n as f64 + 1.0) < to;
                Value::Text(text(0)?.chars().enumerate().filter(|c| within(c.0)).map(|c| c.1).collect())
            }
            "string-length" => Value::Number(text(0)?.chars().count() as f64),
            "normalize-space" => Value::Text(squeeze(&text(0)?)),
            "translate" => {
                let (from, to) = (text(1)?, text(2)?);
                let mut to = to.chars();
                let mut table = HashMap::new();
                for c in from.chars() {
                    let into = to.next();
                    table.entry(c).or_insert(into);
                }
                Value::Text(
                    text(0)?.chars().filter_map(|c| table.get(&c).copied().unwrap_or(Some(c))).collect(),
                )
            }
            "boolean" => Value::Truth(truth(&value(0)?)),
            "not" => Value::Truth(!truth(&value(0)?)),
            "true" => Value::Truth(true),
            "false" => Value::Truth(false),
            "lang" => {
                let wanted = text(0)?.to_ascii_lowercase();
                let said = above(now.0.0).find_map(|i| dom.attr(i, "xml:lang").or(dom.attr(i, "lang")));
                let said = said.unwrap_or("").to_ascii_lowercase();
                let rest = said.strip_prefix(&*wanted);
                Value::Truth(rest.is_some_and(|r| r.is_empty() || r.starts_with('-')))
            }
            "number" => Value::Number(count(0)?),
            "sum" => {
                let mut sum = 0.0;
                for at in nodes(value(0)?)? {
                    sum += number(&self.said(at)?);
                }
                Value::Number(sum)
            }
            "floor" => Value::Number(count(0)?.floor()),
            "ceiling" => Value::Number(count(0)?.ceil()),
            _ => Value::Number(round(count(0)?)),
        })
    }
}

fn nodes(value: Value) -> Result<Vec<At>> {
    match value {
        Value::Nodes(all) => Ok(all),
        _ => bail!("a path goes on after something that is no element"),
    }
}

fn truth(value: &Value) -> bool {
    match value {
        Value::Nodes(all) => !all.is_empty(),
        Value::Text(text) => !text.is_empty(),
        Value::Number(n) => *n != 0.0 && !n.is_nan(),
        Value::Truth(truth) => *truth,
    }
}

fn number(text: &str) -> f64 {
    let text = text.trim_matches([' ', '\t', '\r', '\n']);
    let plain = text.bytes().all(|b| b.is_ascii_digit() || b == b'.' || b == b'-');
    if plain { text.parse().unwrap_or(f64::NAN) } else { f64::NAN }
}

fn round(n: f64) -> f64 {
    (n + 0.5).floor()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom;

    #[test]
    fn paths() {
        let html = "<html lang=en-GB><body><div id=a class='x y'><h2>One</h2><a href=/1>l1</a> <b>5</b></div>\
             <div id=b class=x><h2>Two</h2><a href=/2>l2</a> <b>7</b><p>t<i>u</i>v</div><p>end</p>";
        let dom = dom::parse(html);
        let page = Page::new(&dom);
        let second = (dom.one(0, "#b").unwrap(), 0);
        for (path, want) in [
            ("//div/h2", "One"),
            ("//div[2]/h2", "Two"),
            ("(//h2)[last()]", "Two"),
            ("//h2[last()]", "One"),
            ("h2", "Two"),
            (".//a/@href", "/2"),
            ("concat('http://q', a/@href, \"!\")", "http://q/2!"),
            ("//a[@href='/1']/following::h2/text()", "Two"),
            ("//b[. > 6]", "7"),
            ("//b[.>6]/../@id", "b"),
            ("sum(//b) * 2 - 4 div 2", "22"),
            ("count(//div | //h2 | //div)", "4"),
            ("//*[contains(concat(' ', @class, ' '), ' y ')]/h2", "One"),
            ("count(//div[@class = 'x' or not(@class)])", "1"),
            ("ancestor::html/@lang", "en-GB"),
            ("boolean(self::div[lang('en')])", "true"),
            ("preceding-sibling::*[1]/@id", "a"),
            ("preceding::b", "5"),
            ("count(preceding::*)", "4"),
            ("local-name(following-sibling::node())", "p"),
            ("translate(substring('  abcdef', 3, 4), 'abc', 'X')", "Xd"),
            ("substring('12345', 1.5, 2.6)", "234"),
            ("substring-after(a/@href, '/') + 1", "3"),
            ("string(1 = 1.0) ", "true"),
            ("- - 3 mod 2", "1"),
            ("1 div 0", "Infinity"),
            ("string(//none)", ""),
            ("//p/node()[2]", "u"),
            ("id('a zz')/h2", "One"),
            ("name(/*)", "html"),
            ("div-x", ""),
            ("//div[@id != 'a']/@id", "b"),
            ("normalize-space(p)", "tuv"),
        ] {
            let got = read(path).and_then(|e| page.line(&e, second));
            assert_eq!(got.unwrap_or_else(|e| e.to_string()), want, "{path}");
        }
        for wrong in
            ["", "//", "a[", "a]", "foo()", "contains(a)", "$x", "a b", "'x", "a::b", "1 +", "/..//", "(a"]
        {
            assert!(read(wrong).is_err(), "{wrong}");
        }
        assert!(read(&"(".repeat(9999)).is_err() && read(&"-".repeat(9999)).is_err());
        assert!(read(&("a|".repeat(9000) + "a")).is_err());
        // The deepest one that is taken, where visitors are served.
        let deep = || {
            let dom = dom::parse("<a>1</a>");
            let path = format!("{}1{}{}", "(".repeat(22), "+1".repeat(298), ")".repeat(22));
            assert_eq!(Page::new(&dom).line(&read(&path).unwrap(), (0, 0)).unwrap(), "299");
        };
        std::thread::Builder::new().stack_size(1 << 20).spawn(deep).unwrap().join().unwrap();
    }
}
