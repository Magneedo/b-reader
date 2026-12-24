//! The search language: words, "phrases", /patterns/, -not, OR, (groups) and
//! fields like intitle: or date:, and what they mean in the database.

use anyhow::{Result, bail};
use rusqlite::types::Value;

use super::conf::Val;
use super::regex::Regex;
use crate::add;
use crate::http::Status;
use crate::time::{Date, Zone, day};

#[derive(Debug, PartialEq)]
pub enum Query {
    All(Vec<Query>),
    Any(Vec<Query>),
    Not(Box<Query>),
    /// Articles by number.
    Entry(Vec<i64>),
    Feed(Vec<i64>),
    Category(Vec<i64>),
    /// Labels by number; an empty list means any label.
    Label(Vec<i64>),
    Named(Vec<String>),
    /// A time from and to, both included.
    When(&'static str, Option<i64>, Option<i64>),
    /// Text in one of these columns.
    Has(&'static [&'static str], String),
    Fits(&'static [&'static str], String),
    Tag(String),
}

/// Columns that a word looks at, and how a pattern sees them.
const TEXT: &[&str] = &["e.title", "ifnull(e.content,'')"];
const TITLE: &[&str] = &["e.title"];
const CONTENT: &[&str] = &["ifnull(e.content,'')"];
const LINK: &[&str] = &["e.link"];
const AUTHOR: &[&str] = &["replace(ifnull(e.author,''),';',char(10))"];
const TAGS: &[&str] = &["replace(replace(ifnull(e.tags,''),' #','#'),'#',char(10))"];

pub struct Reader<'a> {
    pub zone: &'a Zone,
    pub now: i64,
    /// The saved queries that search: may name.
    pub saved: Option<&'a Val>,
    pub longest: usize,
    pub deepest: usize,
}

struct Text<'a> {
    text: &'a str,
    at: usize,
    depth: usize,
    by: &'a Reader<'a>,
    /// Inside a saved query others are not looked up, or they could go in circles.
    nested: bool,
}

/// A value behind a field, or a term of its own.
enum Word {
    Plain(String),
    Pattern(String),
}

impl Reader<'_> {
    pub fn read(&self, text: &str) -> Result<Query> {
        if text.len() > self.longest {
            bail!(Status(400));
        }
        Text { text, at: 0, depth: 0, by: self, nested: false }.any()
    }
}

impl Text<'_> {
    fn rest(&self) -> &str {
        &self.text[self.at..]
    }

    fn peek(&self) -> char {
        self.rest().chars().next().unwrap_or('\0')
    }

    fn done(&self) -> bool {
        self.at >= self.text.len()
    }

    /// Whether the word OR stands here, on its own.
    fn or(&self) -> bool {
        let rest = self.rest();
        let two = rest.get(..2).is_some_and(|w| w.eq_ignore_ascii_case("or"));
        two && !rest[2..].starts_with(|c: char| !c.is_whitespace() && c != '(' && c != ')')
    }

    fn any(&mut self) -> Result<Query> {
        let mut any = vec![];
        loop {
            let all = self.all()?;
            if all != Query::All(vec![]) {
                any.push(all);
            }
            if !self.or() {
                break;
            }
            self.at += 2;
        }
        Ok(match any.len() {
            0 => Query::All(vec![]),
            1 => any.remove(0),
            _ => Query::Any(any),
        })
    }

    fn all(&mut self) -> Result<Query> {
        let mut all: Vec<Query> = vec![];
        loop {
            let rest = self.rest();
            self.at += rest.len() - rest.trim_start().len();
            if self.done() || self.or() {
                break;
            }
            if self.peek() == ')' {
                if self.depth > 0 {
                    break;
                }
                // Closes nothing.
                self.at += 1;
                continue;
            }
            let not = matches!(self.peek(), '!' | '-')
                && self.rest()[1..].starts_with(|c: char| !c.is_whitespace() && c != ')');
            self.at += not as usize;
            let item = if self.peek() == '(' {
                self.depth += 1;
                if self.depth > self.by.deepest {
                    bail!(Status(400));
                }
                self.at += 1;
                let group = self.any()?;
                self.at += (self.peek() == ')') as usize;
                self.depth -= 1;
                Some(group).filter(|g| *g != Query::All(vec![]))
            } else {
                self.term()?
            };
            match item {
                Some(item) if not => all.push(Query::Not(Box::new(item))),
                Some(item) => join(&mut all, item),
                None => {}
            }
        }
        Ok(if all.len() == 1 { all.remove(0) } else { Query::All(all) })
    }

    fn term(&mut self) -> Result<Option<Query>> {
        let rest = self.rest();
        let end = rest.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(rest.len());
        let (name, colon) = (rest[..end].to_string(), rest[end..].starts_with(':'));
        if self.peek() == '#' {
            self.at += 1;
            return Ok(match self.word(true) {
                Word::Pattern(p) => Some(Query::Fits(TAGS, p)),
                Word::Plain(tag) => filled(tag.replace('+', " ").trim()).map(Query::Tag),
            });
        }
        let columns = match name.as_str() {
            "intitle" if colon => TITLE,
            "intext" if colon => CONTENT,
            "author" if colon => AUTHOR,
            "inurl" if colon => LINK,
            // Without a number it is a word like any other.
            "e" | "f" | "c" | "L" | "l" | "S"
                if rest[end..].starts_with(|c| c == ':')
                    && rest[end + 1..].starts_with(|c: char| c.is_ascii_digit() || c == ',' || c == '*') =>
            {
                self.at += end + 1;
                return Ok(self.numbers(&name));
            }
            "date" | "pubdate" | "mdate" | "userdate" if colon => {
                self.at += end + 1;
                let rest = self.rest();
                let value = rest[..rest.find(char::is_whitespace).unwrap_or(rest.len())].to_string();
                let value = value.split(['(', ')']).next().unwrap_or("");
                self.at += value.len();
                let (from, to) = span(value, self.by.zone, self.by.now);
                let column = match name.as_str() {
                    "date" => "id",
                    "pubdate" => "date",
                    "mdate" => "lastModified",
                    _ => "lastUserModified",
                };
                return Ok((from.is_some() || to.is_some()).then_some(Query::When(column, from, to)));
            }
            "label" | "labels" | "search" if colon => {
                self.at += end + 1;
                let Word::Plain(value) = self.word(true) else {
                    return Ok(None);
                };
                if name == "search" {
                    let saved = self.by.saved.filter(|_| !self.nested);
                    let query = saved.and_then(|s| s.items().find(|q| q.get("name").str() == value));
                    return self.saved(query.into_iter());
                }
                let names: Vec<_> = value.split(',').filter_map(filled).collect();
                return Ok((!names.is_empty()).then_some(Query::Named(names)));
            }
            _ => {
                return Ok(match self.word(false) {
                    Word::Pattern(p) => Some(Query::Fits(TEXT, p)),
                    Word::Plain(text) => filled(&text).map(|t| Query::Has(TEXT, t)),
                });
            }
        };
        self.at += end + 1;
        Ok(match self.word(true) {
            Word::Pattern(p) => Some(Query::Fits(columns, p)),
            Word::Plain(text) => filled(&text).map(|t| Query::Has(columns, t)),
        })
    }

    /// Behind e:, f:, c:, L: or S:
    fn numbers(&mut self, name: &str) -> Option<Query> {
        let rest = self.rest();
        let end = rest.find(|c: char| !c.is_ascii_digit() && c != ',').unwrap_or(rest.len());
        let ids: Vec<i64> = rest[..end].split(',').filter_map(|n| n.parse().ok()).collect();
        let any = end == 0 && rest.starts_with('*');
        self.at += end + any as usize;
        match name {
            "L" | "l" if any => Some(Query::Label(vec![])),
            _ if ids.is_empty() => None,
            "e" => Some(Query::Entry(ids)),
            "f" => Some(Query::Feed(ids)),
            "c" => Some(Query::Category(ids)),
            "S" => {
                let all = self.by.saved.filter(|_| !self.nested)?.map();
                let some = ids.iter().filter_map(|i| Some(&all.get(*i as usize)?.1));
                self.saved(some).ok()?
            }
            _ => Some(Query::Label(ids)),
        }
    }

    /// The searches of saved queries, any of them.
    fn saved<'b>(&self, queries: impl Iterator<Item = &'b Val>) -> Result<Option<Query>> {
        let mut any = vec![];
        for query in queries {
            let text = query.get("search").str();
            let query = Text { text, at: 0, depth: 0, by: self.by, nested: true }.any()?;
            any.extend(Some(query).filter(|q| *q != Query::All(vec![])));
        }
        Ok((!any.is_empty()).then_some(Query::Any(any)))
    }

    /// "a phrase", /a pattern/im or everything up to the next space.
    fn word(&mut self, field: bool) -> Word {
        let rest = self.rest();
        let first = self.peek();
        // The end mark, unless a backslash stands before it.
        let end = |mark: char| {
            let mut escaped = false;
            rest.char_indices().skip(1).find(|(_, c)| {
                let found = *c == mark && !escaped;
                escaped = *c == '\\' && !escaped;
                found
            })
        };
        if first == '/'
            && let Some((at, _)) = end('/').filter(|e| e.0 > 1)
        {
            let flags = rest[at + 1..].find(|c| c != 'i' && c != 'm').unwrap_or(rest.len() - at - 1);
            let pattern = rest[..at + 1 + flags].to_string();
            self.at += pattern.len();
            return Word::Pattern(pattern);
        }
        if (first == '"' || first == '\'')
            && let Some((at, _)) = end(first)
        {
            let text = rest[1..at].replace(&format!("\\{first}"), &first.to_string());
            self.at += at + 1;
            return Word::Plain(text);
        }
        let mut out = String::new();
        let mut chars = rest.char_indices().peekable();
        let mut to = rest.len();
        while let Some((at, c)) = chars.next() {
            match c {
                '\\' if chars.peek().is_some_and(|n| n.1 == '(' || n.1 == ')') => {
                    out.extend(chars.next().map(|n| n.1));
                }
                '(' | ')' => {
                    to = at;
                    break;
                }
                '"' if field => {
                    to = at;
                    break;
                }
                c if c.is_whitespace() => {
                    to = at;
                    break;
                }
                c => out.push(c),
            }
        }
        self.at += to;
        Word::Plain(out)
    }
}

/// Adds a term. "f:1 f:2" means either.
fn join(all: &mut Vec<Query>, mut item: Query) {
    for old in all.iter_mut() {
        match (old, &mut item) {
            (Query::Feed(old), Query::Feed(new))
            | (Query::Entry(old), Query::Entry(new))
            | (Query::Category(old), Query::Category(new)) => return old.append(new),
            _ => {}
        }
    }
    all.push(item);
}

fn filled(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_string())
}

impl Query {
    /// The lowest priority of feeds that the search asks for by number.
    pub fn reveals(&self) -> Option<i64> {
        match self {
            Query::All(q) | Query::Any(q) => q.iter().filter_map(Query::reveals).min(),
            Query::Feed(_) => Some(super::store::HIDDEN),
            Query::Category(_) => Some(super::store::CATEGORY),
            _ => None,
        }
    }

    /// Appends the condition on the tables e (entry) and f (its feed). It is
    /// always true or false, never null.
    pub fn sql(&self, out: &mut String, values: &mut Vec<Value>) {
        let list = |ids: &[i64]| ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        let mut each = |out: &mut String, parts: &[Query], by: &str, none: &str| {
            out.push('(');
            for (i, part) in parts.iter().enumerate() {
                out.push_str(if i > 0 { by } else { "" });
                part.sql(out, values);
            }
            out.push_str(if parts.is_empty() { none } else { "" });
            out.push(')');
        };
        match self {
            Query::All(parts) => each(out, parts, " AND ", "1"),
            Query::Any(parts) => each(out, parts, " OR ", "0"),
            Query::Not(part) => {
                out.push_str("NOT ");
                each(out, std::slice::from_ref(part), "", "");
            }
            Query::Entry(ids) => add!(out, "e.id IN ({})", list(ids)),
            Query::Feed(ids) => add!(out, "e.id_feed IN ({})", list(ids)),
            Query::Category(ids) => {
                add!(out, "e.id_feed IN (SELECT id FROM feed WHERE category IN ({}))", list(ids))
            }
            Query::Label(ids) if ids.is_empty() => {
                out.push_str("EXISTS (SELECT 1 FROM entrytag WHERE id_entry=e.id)")
            }
            Query::Label(ids) => {
                add!(out, "e.id IN (SELECT id_entry FROM entrytag WHERE id_tag IN ({}))", list(ids))
            }
            Query::Named(names) => {
                let marks = vec!["?"; names.len()].join(",");
                add!(
                    out,
                    "e.id IN (SELECT id_entry FROM entrytag t JOIN tag n ON n.id=t.id_tag WHERE n.name IN ({marks}))"
                );
                values.extend(names.iter().map(|n| Value::Text(escape(n))));
            }
            Query::When(column, from, to) => {
                let unit = if *column == "id" { 1_000_000 } else { 1 };
                let (low, high) = (from.unwrap_or(i64::MIN / unit), to.unwrap_or(i64::MAX / unit));
                let (low, high) = (low.saturating_mul(unit), high.saturating_mul(unit));
                add!(out, "ifnull(e.{column},0) BETWEEN {low} AND {high}");
            }
            Query::Has(columns, text) => {
                let text = escape(text).replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
                self.columns(out, columns, "LIKE ? ESCAPE '\\'", values, format!("%{text}%"));
            }
            Query::Fits(columns, pattern) => {
                self.columns(out, columns, "REGEXP ?", values, pattern.clone());
            }
            Query::Tag(tag) => {
                let tag = escape(tag).replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
                out.push_str("(' '||trim(ifnull(e.tags,''))||' #') LIKE ? ESCAPE '\\'");
                values.push(Value::Text(format!("% #{tag} #%")));
            }
        }
    }

    fn columns(
        &self,
        out: &mut String,
        columns: &[&str],
        test: &str,
        values: &mut Vec<Value>,
        value: String,
    ) {
        out.push('(');
        for (i, column) in columns.iter().enumerate() {
            add!(out, "{}{column} {test}", if i > 0 { " OR " } else { "" });
            values.push(Value::Text(value.clone()));
        }
        out.push(')');
    }
}

/// Texts are stored with these letters escaped, but quotes left alone.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Patterns in a search: the function behind REGEXP.
pub fn install(db: &rusqlite::Connection) -> rusqlite::Result<()> {
    use rusqlite::functions::FunctionFlags;
    let how = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    db.create_scalar_function("regexp", 2, how, |c| {
        type Failed = Box<dyn std::error::Error + Send + Sync>;
        let regex = c.get_or_create_aux(0, |v| Ok::<_, Failed>(Regex::delimited(v.as_str()?)))?;
        let text = c.get_raw(1).as_bytes().unwrap_or(b"");
        let text = String::from_utf8_lossy(text);
        let mut left = LEFT.get();
        let found = regex.as_ref().as_ref().is_some_and(|r| r.fits(&text, &mut left));
        LEFT.set(left);
        if left == 0 { Err(rusqlite::Error::UserFunctionError("too slow".into())) } else { Ok(found) }
    })
}

/// The work all patterns of one search may cause; about a third of a second.
const WORK: usize = 60_000_000;

thread_local! {
    static LEFT: std::cell::Cell<usize> = const { std::cell::Cell::new(WORK) };
}

/// Call it before a search.
pub fn refill() {
    LEFT.set(WORK);
}

/// Puts a term in quotes when it needs them.
pub fn quote(text: &str) -> String {
    let plain = !text.is_empty() && !text.contains([' ', '"', '\'', '\\', '/', ':', '(', ')', '\t', '\n']);
    if plain && !text.eq_ignore_ascii_case("or") && !text.starts_with(['-', '!', '#']) {
        return text.to_string();
    }
    format!("\"{}\"", text.replace('"', "\\\""))
}

// ------------------------------------------------------------------- times

/// "2024-03", "2024-03-01/04", "P1W" or "2024-03-01/P2D": the first and the last
/// second of it, on the reader's clock.
fn span(text: &str, zone: &Zone, now: i64) -> (Option<i64>, Option<i64>) {
    let text = text.trim().replace("--", "/").replace(' ', "T").to_ascii_uppercase();
    let (one, two) = text.split_once('/').map_or((&*text, None), |(a, b)| (a, Some(b)));
    let one = bare(one);
    let length = |t: &str| t.starts_with('P');
    let two = match two {
        None if length(&one) => String::new(),
        None => one.clone(),
        // Without a year it goes on from the first date: 2024-03-01/04
        Some(b) if !b.is_empty() && !length(b) && !one.is_empty() && !length(&one) => {
            let year = b.len() >= 4 && b.bytes().take(4).all(|b| b.is_ascii_digit());
            let b = bare(b);
            let start = one.len().saturating_sub(b.len());
            if year { b } else { format!("{}{b}", one.get(..start).unwrap_or("")) }
        }
        Some(b) => bare(b),
    };
    let mut from = if length(&one) { None } else { moment(&one, false, zone) };
    let to = match () {
        _ if two.is_empty() => None,
        _ if length(&two) => shift(from.unwrap_or(now), &two, 1, zone).map(|t| t - 1),
        _ => moment(&two, !length(&one), zone),
    };
    if length(&one) {
        from = shift(to.unwrap_or(now), &one, -1, zone).map(|t| t + 1);
    }
    (from, to)
}

/// Without its delimiters: 2024-03-01T10:30+01:00 → 20240301T1030+0100
fn bare(date: &str) -> String {
    let (d, t) = date.split_once('T').unwrap_or((date, ""));
    let time: String = t.chars().filter(|c| *c != ':').collect();
    let zone = time.len().checked_sub(5).filter(|at| time.is_char_boundary(*at));
    let (time, zone) = match zone.map(|at| time.split_at(at)) {
        Some((t, z)) if z.starts_with(['+', '-']) => (t.replace('-', ""), z.to_string()),
        _ => (time.replace('-', ""), String::new()),
    };
    let d = if date.starts_with('P') { return date.to_string() } else { d.replace(['-', ':'], "") };
    if t.is_empty() { d } else { format!("{d}T{time}{zone}") }
}

/// The first or the last second of a date that may lack its end.
fn moment(date: &str, last: bool, zone: &Zone) -> Option<i64> {
    let (d, t) = date.split_once('T').unwrap_or((date, ""));
    let number = |t: &str, from: usize, to: usize, none: i64| match t.get(from..to) {
        Some(part) => part.bytes().all(|b| b.is_ascii_digit()).then(|| part.parse().ok())?,
        None if t.len() <= from => Some(none),
        None => None,
    };
    let (year, month) = (number(d, 0, 4, 0)?, number(d, 4, 6, if last { 12 } else { 1 })?);
    let days = |y, m: i64| day(y + m / 12, (m % 12 + 1) as u32, 1) - day(y, m as u32, 1);
    if d.len() < 4 || d.len() > 8 || !(1..=12).contains(&month) {
        return None;
    }
    let dayn = number(d, 6, 8, if last { days(year, month) } else { 1 })?;
    let end = t.find(['+', '-', 'Z']).unwrap_or(t.len());
    let (clock, offset) = t.split_at(end);
    let none = if last { 59 } else { 0 };
    let hour = number(clock, 0, 2, if last { 23 } else { 0 })?;
    let seconds = hour * 3600 + number(clock, 2, 4, none)? * 60 + number(clock, 4, 6, none)?;
    if !(1..=days(year, month)).contains(&dayn) || seconds >= 86_400 {
        return None;
    }
    let at = day(year, month as u32, dayn as u32) * 86_400 + seconds;
    Some(match offset {
        "" => local(at, zone),
        "Z" => at,
        _ => {
            let n: i64 = offset[1..].parse().ok()?;
            at - if offset.starts_with('-') { -1 } else { 1 } * (n / 100 * 3600 + n % 100 * 60)
        }
    })
}

/// The moment when a clock in the zone shows this.
pub fn local(clock: i64, zone: &Zone) -> i64 {
    clock - zone.at(clock - zone.at(clock).0 as i64).0 as i64
}

/// Moves a moment by a length like P1Y2M3W4DT5H6M7S, along the calendar.
fn shift(at: i64, length: &str, sign: i64, zone: &Zone) -> Option<i64> {
    let (mut months, mut days, mut seconds, mut time) = (0i64, 0i64, 0i64, false);
    let mut rest = length.strip_prefix('P')?;
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('T') {
            (time, rest) = (true, after);
            continue;
        }
        let digits = rest.find(|c: char| !c.is_ascii_digit())?;
        let n: i64 = rest[..digits].parse().ok().filter(|n| *n < 1_000_000)?;
        match (rest.as_bytes()[digits], time) {
            (b'Y', false) => months += n * 12,
            (b'M', false) => months += n,
            (b'W', false) => days += n * 7,
            (b'D', false) => days += n,
            (b'H', true) => seconds += n * 3600,
            (b'M', true) => seconds += n * 60,
            (b'S', true) => seconds += n,
            _ => return None,
        }
        rest = &rest[digits + 1..];
    }
    if months == 0 && days == 0 {
        return Some(at + sign * seconds);
    }
    let d = Date::of(at + zone.at(at).0 as i64);
    let month = d.year * 12 + d.month as i64 - 1 + sign * months;
    let first = day(month.div_euclid(12), month.rem_euclid(12) as u32 + 1, 1);
    let clock = (d.hour * 3600 + d.minute * 60 + d.second) as i64;
    Some(local((first + d.day as i64 - 1 + sign * days) * 86_400 + clock, zone) + sign * seconds)
}

/// The moment a length like P10D before now.
pub fn ago(length: &str, now: i64, zone: &Zone) -> Option<i64> {
    shift(now, length, -1, zone)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time;

    fn sql(text: &str) -> String {
        let saved = Val::from_json(r#"[{"name":"a b","search":"x OR search:b"},{"name":"b","search":"y"}]"#);
        let zone = Zone::load("America/New_York").unwrap();
        let by = Reader { zone: &zone, now: 1_700_000_000, saved: saved.as_ref(), longest: 200, deepest: 5 };
        let (mut out, mut values) = (String::new(), vec![]);
        match by.read(text) {
            Ok(query) => query.sql(&mut out, &mut values),
            Err(_) => return "refused".into(),
        }
        for value in values {
            let Value::Text(value) = value else { panic!() };
            out = out.replacen('?', &format!("[{value}]"), 1);
        }
        for (long, short) in [
            (" LIKE ", "~"),
            (" REGEXP ", "="),
            (" ESCAPE '\\'", ""),
            ("ifnull(e.content,'')", "c"),
            ("(' '||trim(ifnull(e.tags,''))||' #')", "tags"),
            ("e.title", "t"),
        ] {
            out = out.replace(long, short);
        }
        out
    }

    #[test]
    fn searches() {
        let word = |w: &str| format!("(t~[%{w}%] OR c~[%{w}%])");
        assert_eq!(sql(""), "(1)");
        assert_eq!(sql(" foo "), word("foo"));
        assert_eq!(sql("a&b \"c d\""), format!("({} AND {})", word("a&amp;b"), word("c d")));
        assert_eq!(sql("a b OR c"), format!("(({} AND {}) OR {})", word("a"), word("b"), word("c")));
        assert_eq!(sql("(a or b) -c"), format!("(({} OR {}) AND NOT ({}))", word("a"), word("b"), word("c")));
        assert_eq!(sql("!(a b)"), format!("NOT (({} AND {}))", word("a"), word("b")));
        assert_eq!(
            sql("a\\(b\\) - oregon"),
            format!("({} AND {} AND {})", word("a(b)"), word("-"), word("oregon"))
        );
        assert_eq!(sql("OR a OR"), word("a"));
        assert_eq!(sql("a) ((b"), format!("({} AND {})", word("a"), word("b")));
        assert_eq!(sql("intitle:'x y' inurl:/a (b)/i"), "((t~[%x y%]) AND (e.link=[/a (b)/i]))");
        assert_eq!(sql("intitle: 50%_\\"), word("50\\%\\_\\\\"));
        assert_eq!(sql("#a+b -#\"c\""), "(tags~[% #a b #%] AND NOT (tags~[% #c #%]))");
        assert_eq!(sql("f:1,2 f:3 !f:4"), "(e.id_feed IN (1,2,3) AND NOT (e.id_feed IN (4)))");
        assert_eq!(
            sql("L:* -l:1"),
            "(EXISTS (SELECT 1 FROM entrytag WHERE id_entry=e.id) AND NOT (e.id IN (SELECT id_entry FROM entrytag WHERE id_tag IN (1))))"
        );
        assert_eq!(sql("search:\"a b\" S:1"), format!("(({}) AND ({}))", word("x"), word("y")));
        assert_eq!(sql("search:none f:x http://a"), format!("({} AND {})", word("f:x"), word("http://a")));
        assert_eq!(
            sql("\"a \\\" b\" 'tis \""),
            format!("({} AND {} AND {})", word("a \" b"), word("'tis"), word("\""))
        );
        assert_eq!(sql(&"(".repeat(6)), "refused");
        assert_eq!(sql(&"a".repeat(201)), "refused");
        assert_eq!(quote("a\"b c"), "\"a\\\"b c\"");
    }

    #[test]
    fn spans() {
        let zone = Zone::load("America/New_York").unwrap();
        let now = time::parse("2024-03-10T12:00:00-0400").unwrap();
        for (text, from, to) in [
            ("2014", "2014-01-01T00:00:00-0500", "2014-12-31T23:59:59-0500"),
            ("201402", "2014-02-01T00:00:00-0500", "2014-02-28T23:59:59-0500"),
            ("2014-05-30T13", "2014-05-30T13:00:00-0400", "2014-05-30T13:59:59-0400"),
            ("2014-05-30T13:30Z", "2014-05-30T13:30:00Z", "2014-05-30T13:30:59Z"),
            ("2014-02/2014-04", "2014-02-01T00:00:00-0500", "2014-04-30T23:59:59-0400"),
            ("2014-02-03--05", "2014-02-03T00:00:00-0500", "2014-02-05T23:59:59-0500"),
            ("2014-02-03T22:00/22:15", "2014-02-03T22:00:00-0500", "2014-02-03T22:15:59-0500"),
            ("2014-03/", "2014-03-01T00:00:00-0500", ""),
            ("/2014-03", "", "2014-03-31T23:59:59-0400"),
            ("2014-03-01/P1M", "2014-03-01T00:00:00-0500", "2014-03-31T23:59:59-0400"),
            ("P1W", "2024-03-03T12:00:01-0500", ""),
            ("PT5H/", "2024-03-10T07:00:01-0400", ""),
            ("P1Y/2014-05-25T23:59:59", "2013-05-26T00:00:00-0400", "2014-05-25T23:59:59-0400"),
            ("2014-13", "", ""),
            ("2014-02-30", "", ""),
            ("yesterday", "", ""),
            ("P", "", ""),
            ("P99999999999999D", "", ""),
            ("ü/é", "", ""),
        ] {
            assert_eq!(span(text, &zone, now), (time::parse(from), time::parse(to)), "{text}");
        }
    }
}
