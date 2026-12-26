//! Markdown → HTML, which the reader takes from there: CommonMark with
//! tables, footnotes, strikethrough, task lists, wiki links, math as it is
//! typed, and typographic quotes, dashes and ellipses.

use std::collections::HashMap;

pub fn html(text: &str) -> String {
    let lines: Vec<String> = text.lines().map(|l| expand(l, 0)).collect();
    let mut md = Markdown::default();
    let mut from = 0;
    if lines.first().is_some_and(|l| l.trim_end() == "---") {
        let end = lines[1..].iter().position(|l| l.trim_end() == "---");
        from = end.filter(|i| *i > 0).map_or(0, |i| i + 2);
    }
    let mut fence: Option<&str> = None;
    for (i, line) in lines.iter().enumerate().skip(from) {
        let line = line.trim_start_matches([' ', '>']);
        match fence {
            Some(f) if line.starts_with(f) => fence = None,
            Some(_) => {}
            None if line.starts_with("```") => fence = Some("```"),
            None if line.starts_with("~~~") => fence = Some("~~~"),
            None => {
                if let Some((label, _)) = footnote(line) {
                    md.notes.insert(label, 0);
                } else if let Some((label, target, _)) = definition(&lines[i..]) {
                    md.links.entry(label).or_insert(target);
                }
            }
        }
    }
    md.blocks(&lines[from..], false);
    md.out
}

/// Tabs at the start of a text, which is this far in, become the spaces they
/// stand for.
fn expand(text: &str, column: usize) -> String {
    let rest = text.trim_start_matches([' ', '\t']);
    let mut at = column;
    for c in text[..text.len() - rest.len()].chars() {
        at += if c == '\t' { 4 - at % 4 } else { 1 };
    }
    " ".repeat(at - column) + rest
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn blank(line: &str) -> bool {
    line.trim().is_empty()
}

fn label(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    words.join(" ").to_lowercase()
}

/// `[name]: address "title"`, which may take up to three lines: how many.
fn definition(lines: &[String]) -> Option<(String, String, usize)> {
    let line = |i: usize| {
        lines
            .get(i)
            .map_or("", |l| l.trim_start_matches([' ', '>']))
    };
    let (name, rest) = line(0).strip_prefix('[')?.split_once("]:")?;
    let below = blank(rest) as usize;
    let rest = if below == 1 { line(1) } else { rest };
    let (target, rest) = destination(rest.trim())?;
    let titled = |text: &str| {
        let pairs = [('"', '"'), ('\'', '\''), ('(', ')')];
        let fits = |(a, b)| text.len() > 1 && text.starts_with(a) && text.ends_with(b);
        pairs.into_iter().any(fits)
    };
    let more = blank(rest) && titled(line(below + 1).trim());
    let fits = blank(rest) || (rest.starts_with([' ', '\t']) && titled(rest.trim()));
    (fits && !blank(name)).then(|| (label(name), target, 1 + below + more as usize))
}

/// A line that goes on with a paragraph from outside is never more than that.
fn lazy(line: &str) -> String {
    let text = line.trim_start();
    let more = text.starts_with(['>', '#', '-', '+', '*', '=', '_', '|']);
    if more {
        format!("\\{text}")
    } else {
        text.to_string()
    }
}

/// `[^name]: text`
fn footnote(line: &str) -> Option<(String, &str)> {
    let (name, rest) = line.strip_prefix("[^")?.split_once("]:")?;
    (!name.contains([' ', ']'])).then(|| (name.to_string(), rest))
}

/// A link's address at the start of `text`, and what comes after it.
fn destination(text: &str) -> Option<(String, &str)> {
    if text.is_empty() {
        return None;
    }
    if let Some(rest) = text.strip_prefix('<') {
        let end = rest
            .find(['>', '\n'])
            .filter(|&i| rest[i..].starts_with('>'))?;
        return Some((unescape(&rest[..end]), &rest[end + 1..]));
    }
    let (mut depth, mut escaped) = (0, false);
    let end = text.find(|c: char| {
        if std::mem::take(&mut escaped) {
            return false;
        }
        match c {
            '\\' => escaped = true,
            '(' => depth += 1,
            ')' if depth == 0 => return true,
            ')' => depth -= 1,
            _ => return c.is_ascii_whitespace() || c.is_ascii_control(),
        }
        false
    });
    let end = end.unwrap_or(text.len());
    (depth == 0).then(|| (unescape(&text[..end]), &text[end..]))
}

fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match chars.peek() {
            Some(n) if c == '\\' && n.is_ascii_punctuation() => {}
            _ => escape(&mut out, c),
        }
        if c == '\\'
            && let Some(n) = chars.next_if(char::is_ascii_punctuation)
        {
            escape(&mut out, n);
        }
    }
    out
}

fn escape(out: &mut String, c: char) {
    match c {
        '<' => out.push_str("&lt;"),
        '>' => out.push_str("&gt;"),
        '"' => out.push_str("&quot;"),
        c => out.push(c),
    }
}

/// Code is shown as it is, entities too.
fn literal(text: &str) -> String {
    let text = text.replace('&', "&amp;").replace('<', "&lt;");
    text.replace('>', "&gt;")
}

/// The run of ` or ~ that starts a block of code.
fn fence(line: &str) -> Option<&str> {
    let text = line.trim_start_matches(' ');
    let c = text.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let run = &text[..text.len() - text.trim_start_matches(c).len()];
    let fits = indent(line) < 4 && run.len() > 2;
    (fits && (c == '~' || !text[run.len()..].contains('`'))).then_some(run)
}

fn heading(line: &str) -> Option<(usize, &str)> {
    let text = line.trim();
    let level = text.len() - text.trim_start_matches('#').len();
    let rest = &text[level..];
    let fits = (1..7).contains(&level) && indent(line) < 4;
    if !fits || !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let bare = rest.trim_end_matches('#');
    let closed = bare.is_empty() || bare.ends_with([' ', '\t']);
    Some((level, if closed { bare.trim() } else { rest.trim() }))
}

fn is_rule(line: &str) -> bool {
    let mut marks = line.chars().filter(|c| !c.is_whitespace());
    let first = marks.next();
    let count = marks.clone().count();
    matches!(first, Some('*' | '-' | '_'))
        && count > 1
        && indent(line) < 4
        && marks.all(|c| Some(c) == first)
}

/// Marker, number and content of a list item, and how far the content is in.
fn item(line: &str) -> Option<(char, u32, String, usize)> {
    let start = indent(line);
    let text = &line[start..];
    let digits = text.len() - text.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let mark = text[digits..].chars().next()?;
    let fits = match digits {
        0 => matches!(mark, '-' | '+' | '*'),
        _ => digits < 10 && matches!(mark, '.' | ')'),
    };
    let rest = &text[(digits + mark.len_utf8()).min(text.len())..];
    if start > 3 || !fits || is_rule(line) || !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let number = text[..digits].parse().unwrap_or(0);
    let by = start + digits + 1;
    let rest = expand(rest, by);
    let gap = if blank(&rest) || indent(&rest) > 4 {
        1
    } else {
        indent(&rest)
    };
    let content = rest.get(gap..).unwrap_or("").to_string();
    Some((mark, number, content, by + gap))
}

const BLOCKS: &str = " address article aside base basefont blockquote body caption center col \
    colgroup dd details dialog dir div dl dt fieldset figcaption figure footer form frame frameset \
    h1 h2 h3 h4 h5 h6 head header hr html iframe legend li link main menu menuitem nav noframes ol \
    optgroup option p param search section summary table tbody td tfoot th thead title tr track ul ";

/// What ends the HTML that starts with this line: a text, or "" for the next
/// blank line.
fn raw(line: &str, in_paragraph: bool) -> Option<&'static str> {
    let text = line.trim_start().strip_prefix('<')?;
    if indent(line) > 3 {
        return None;
    }
    for (start, end) in [("!--", "-->"), ("?", "?>"), ("![CDATA[", "]]>"), ("!", ">")] {
        if text.starts_with(start) {
            return Some(end);
        }
    }
    let name = text.trim_start_matches('/');
    let end = name.find(|c: char| !c.is_ascii_alphanumeric());
    let name = name[..end.unwrap_or(name.len())].to_ascii_lowercase();
    match name.as_str() {
        "" => None,
        "script" => Some("</script>"),
        "pre" => Some("</pre>"),
        "style" => Some("</style>"),
        "textarea" => Some("</textarea>"),
        name if BLOCKS.contains(&format!(" {name} ")) => Some(""),
        _ => {
            let whole = tag(line.trim()).is_some_and(|n| n == line.trim().len());
            (whole && !in_paragraph).then_some("")
        }
    }
}

/// The length of the tag, comment or such at the start of `text`.
fn tag(text: &str) -> Option<usize> {
    let rest = text.strip_prefix('<')?;
    for (start, end) in [("!--", "-->"), ("?", "?>"), ("![CDATA[", "]]>"), ("!", ">")] {
        if let Some(inner) = rest.strip_prefix(start) {
            return Some(1 + start.len() + inner.find(end)? + end.len());
        }
    }
    let name = rest.strip_prefix('/').unwrap_or(rest);
    if !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return None;
    }
    let mut quote = None;
    let mut before = ' ';
    for (i, c) in text.char_indices().skip(1) {
        match quote {
            Some(q) if q == c => quote = None,
            Some(_) => {}
            None if matches!(c, '"' | '\'') && before == '=' => quote = Some(c),
            None if c == '>' => {
                let inner = text[1..i].trim_matches('/');
                let name = inner.split([' ', '\n', '\t', '/']).next()?;
                let named = name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
                return named.then_some(i + 1);
            }
            None if matches!(c, '<' | '"' | '\'' | '`') => return None,
            None => {}
        }
        if !c.is_whitespace() {
            before = c;
        }
    }
    None
}

/// The cells of a table's row.
fn cells(line: &str) -> Vec<String> {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let mut cells = vec![String::new()];
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        let cell = cells.last_mut().expect("never empty");
        match c {
            '\\' if chars.next_if_eq(&'|').is_some() => cell.push('|'),
            '\\' => {
                cell.push(c);
                cell.extend(chars.next());
            }
            '|' if chars.peek().is_some() => cells.push(String::new()),
            '|' => {}
            c => cell.push(c),
        }
    }
    cells
}

fn is_table(head: &str, under: Option<&String>) -> bool {
    let Some(under) = under.filter(|u| u.contains('-') && (head.contains('|') || u.contains('|')))
    else {
        return false;
    };
    let line = |c: &String| {
        let c = c.trim();
        let c = c.strip_prefix(':').unwrap_or(c);
        let c = c.strip_suffix(':').unwrap_or(c);
        !c.is_empty() && c.bytes().all(|b| b == b'-')
    };
    let under = cells(under);
    under.iter().all(line) && under.len() == cells(head).len()
}

#[derive(Default)]
struct Markdown {
    /// Addresses given apart from the text, by label.
    links: HashMap<String, String>,
    /// Footnotes and their numbers, which are given as they come up.
    notes: HashMap<String, usize>,
    numbered: usize,
    /// How many quotes, lists and notes are around the current lines.
    depth: usize,
    out: String,
}

/// A piece of a paragraph: finished, or marks that may become a style.
enum Part {
    Html(String),
    Marks {
        c: char,
        left: usize,
        whole: usize,
        opens: bool,
        closes: bool,
        /// Tags that end here, and that start here.
        ends: String,
        starts: String,
    },
}

struct Bracket {
    part: usize,
    at: usize,
    image: bool,
    dead: bool,
}

impl Markdown {
    fn number(&mut self, name: &str) -> usize {
        let number = self.notes.entry(name.to_string()).or_default();
        if *number == 0 {
            self.numbered += 1;
            *number = self.numbered;
        }
        *number
    }

    /// Whether a paragraph ends before this line.
    fn interrupts(&self, line: &str) -> bool {
        let list = item(line).is_some_and(|(mark, number, text, _)| {
            !blank(&text) && (!matches!(mark, '.' | ')') || number == 1)
        });
        let quote = line.trim_start().starts_with('>') && indent(line) < 4;
        blank(line)
            || list
            || quote
            || heading(line).is_some()
            || fence(line).is_some()
            || is_rule(line)
            || raw(line, true).is_some()
            || (indent(line) < 4 && footnote(line.trim_start()).is_some())
    }

    /// `tight` paragraphs, as in a short list, are not set apart.
    fn blocks(&mut self, lines: &[String], tight: bool) {
        // Deeper than any reader shows: only the words count from here on.
        if self.depth >= 128 {
            let words = lines.iter().map(|l| l.trim_start_matches(['>', ' ']));
            let words = self.inline(&words.collect::<Vec<_>>().join("\n"));
            return self.out.push_str(&words);
        }
        self.depth += 1;
        self.all_blocks(lines, tight);
        self.depth -= 1;
    }

    fn all_blocks(&mut self, lines: &[String], tight: bool) {
        let mut i = 0;
        while i < lines.len() {
            let line = &lines[i];
            let text = line.trim_start();
            if blank(line) {
                i += 1;
            } else if indent(line) > 3 {
                let code = |l: &&String| indent(l) > 3 || blank(l);
                let mut end = i + lines[i..].iter().take_while(code).count();
                while blank(&lines[end - 1]) {
                    end -= 1;
                }
                let inner = lines[i..end].iter().map(|l| l.get(4..).unwrap_or(""));
                self.code(inner);
                i = end;
            } else if let Some(run) = fence(line) {
                let closes = |l: &String| {
                    let t = l.trim();
                    indent(l) < 4
                        && t.starts_with(run)
                        && t.trim_start_matches(&run[..1]).is_empty()
                };
                let after = &lines[i + 1..];
                let count = after.iter().position(closes).unwrap_or(after.len());
                let cut = |l| str::trim_start_matches(l, ' ');
                let inner = after[..count]
                    .iter()
                    .map(|l| match indent(l) < indent(line) {
                        true => cut(l),
                        false => &l[indent(line)..],
                    });
                self.code(inner);
                i += count + 2;
            } else if let Some((level, title)) = heading(line) {
                self.heading(level, title);
                i += 1;
            } else if is_rule(line) {
                self.out.push_str("<hr>\n");
                i += 1;
            } else if text.starts_with('>') {
                i = self.quote(lines, i);
            } else if item(line).is_some() {
                i = self.list(lines, i);
            } else if let Some((name, rest)) = footnote(text) {
                let (inner, end) = self.inside(lines, i + 1, 4, rest.trim_start());
                let number = self.number(&name);
                let id = literal(&name).replace('"', "&quot;");
                self.out
                    .push_str(&format!("<div id=\"{id}\"><sup>{number}</sup>\n"));
                self.blocks(&inner, false);
                self.out.push_str("</div>\n");
                i = end;
            } else if let Some(end) = raw(line, false) {
                loop {
                    self.out.push_str(&lines[i]);
                    self.out.push('\n');
                    let done = !end.is_empty() && lines[i].contains(end);
                    i += 1;
                    if done || i == lines.len() || (end.is_empty() && blank(&lines[i])) {
                        break;
                    }
                }
            } else if is_table(line, lines.get(i + 1)) {
                i = self.table(lines, i);
            } else {
                i = self.paragraph(lines, i, tight);
            }
        }
    }

    fn code<'a>(&mut self, lines: impl Iterator<Item = &'a str>) {
        self.out.push_str("<pre><code>");
        for line in lines {
            self.out.push_str(&literal(line));
            self.out.push('\n');
        }
        self.out.push_str("</code></pre>\n");
    }

    fn heading(&mut self, level: usize, title: &str) {
        // "Title {#name}" can be linked to.
        let named = title.strip_suffix('}').and_then(|t| t.rsplit_once('{'));
        let name = named.and_then(|(_, a)| a.split(' ').find_map(|a| a.strip_prefix('#')));
        let (title, name) = match (named, name) {
            (Some((title, _)), Some(name)) => (title.trim_end(), literal(name)),
            _ => (title, String::new()),
        };
        let inner = self.inline(title);
        let id = if name.is_empty() {
            name
        } else {
            format!(" id=\"{name}\"")
        };
        self.out
            .push_str(&format!("<h{level}{id}>{inner}</h{level}>\n"));
    }

    /// The lines from `from` on that are `by` in, after `first`; and where
    /// they end. A paragraph may go on without being that far in.
    fn inside(
        &self,
        lines: &[String],
        from: usize,
        by: usize,
        first: &str,
    ) -> (Vec<String>, usize) {
        let mut inner = vec![first.to_string()];
        let mut i = from;
        while i < lines.len() {
            let line = &lines[i];
            if blank(line) {
                // An item may start with one blank line, not with two.
                if inner.len() == 1 && blank(&inner[0]) {
                    break;
                }
                inner.push(String::new());
            } else if indent(line) >= by {
                inner.push(line[by..].to_string());
            } else if self.goes_on(&inner, line) {
                inner.push(lazy(line));
            } else {
                break;
            }
            i += 1;
        }
        while inner.len() > 1 && blank(&inner[inner.len() - 1]) {
            inner.pop();
            i -= 1;
        }
        (inner, i)
    }

    /// Whether `line` is more of the paragraph that `inner` ends with.
    fn goes_on(&self, inner: &[String], line: &str) -> bool {
        if self.interrupts(line) || item(line).is_some() {
            return false;
        }
        let Some(mut last) = inner.last().cloned() else {
            return false;
        };
        let fences = inner.iter().filter(|l| fence(l).is_some()).count();
        if fences % 2 == 1 {
            return false;
        }
        loop {
            let l = last.as_str();
            if blank(l) || heading(l).is_some() || is_rule(l) || fence(l).is_some() {
                return false;
            }
            if let Some((_, _, rest, _)) = item(l) {
                last = rest;
            } else if let Some(rest) = l.trim_start().strip_prefix('>') {
                last = rest.strip_prefix(' ').unwrap_or(rest).to_string();
            } else {
                return inner.len() > 1 || indent(l) < 4;
            }
        }
    }

    fn quote(&mut self, lines: &[String], from: usize) -> usize {
        let mut inner: Vec<String> = vec![];
        let mut i = from;
        while i < lines.len() {
            let line = &lines[i];
            match line.trim_start().strip_prefix('>') {
                Some(rest) if indent(line) < 4 => {
                    let rest = expand(rest, indent(line) + 1);
                    inner.push(rest.strip_prefix(' ').unwrap_or(&rest).to_string());
                }
                _ if self.goes_on(&inner, line) => inner.push(lazy(line)),
                _ => break,
            }
            i += 1;
        }
        // "[!NOTE]" says what kind of note it is, not more.
        let kind = inner[0].trim().strip_prefix("[!");
        let kind = kind.and_then(|k| k.strip_suffix(']'));
        let kinds = ["note", "tip", "important", "warning", "caution"];
        if kind.is_some_and(|k| kinds.contains(&k.to_ascii_lowercase().as_str())) {
            inner.remove(0);
        }
        self.out.push_str("<blockquote>\n");
        self.blocks(&inner, false);
        self.out.push_str("</blockquote>\n");
        i
    }

    fn list(&mut self, lines: &[String], from: usize) -> usize {
        let Some((mark, start, ..)) = item(&lines[from]) else {
            return from + 1;
        };
        let mut items = vec![];
        let (mut i, mut loose) = (from, false);
        while let Some((m, _, first, by)) = lines.get(i).and_then(|l| item(l)) {
            if m != mark {
                break;
            }
            let (inner, end) = self.inside(lines, i + 1, by, &first);
            loose |= is_loose(&inner);
            items.push(inner);
            let gap = lines[end..].iter().take_while(|l| blank(l)).count();
            let next = lines.get(end + gap).and_then(|l| item(l));
            i = end;
            if next.is_some_and(|n| n.0 == mark) {
                loose |= gap > 0;
                i += gap;
            }
        }
        let ordered = matches!(mark, '.' | ')');
        self.out.push_str(&match ordered {
            true => format!("<ol start=\"{start}\">\n"),
            false => "<ul>\n".to_string(),
        });
        for mut inner in items {
            self.out.push_str("<li>");
            for (mark, sign) in [("[ ] ", "☐ "), ("[x] ", "☑ "), ("[X] ", "☑ ")] {
                if let Some(rest) = inner[0].strip_prefix(mark) {
                    let rest = rest.to_string();
                    self.out.push_str(sign);
                    inner[0] = rest;
                }
            }
            self.blocks(&inner, !loose);
            self.out.push_str("</li>\n");
        }
        self.out
            .push_str(if ordered { "</ol>\n" } else { "</ul>\n" });
        i
    }

    fn table(&mut self, lines: &[String], from: usize) -> usize {
        self.out.push_str("<table>\n");
        let columns = cells(&lines[from]).len();
        let mut i = from;
        while i < lines.len() && (i <= from + 1 || !self.interrupts(&lines[i])) {
            if i != from + 1 {
                self.out.push_str("<tr>");
                let name = if i == from { "th" } else { "td" };
                let mut row = cells(&lines[i]);
                row.resize(columns, String::new());
                for cell in row {
                    let inner = self.inline(cell.trim());
                    self.out.push_str(&format!("<{name}>{inner}</{name}>"));
                }
                self.out.push_str("</tr>\n");
            }
            i += 1;
        }
        self.out.push_str("</table>\n");
        i
    }

    fn paragraph(&mut self, lines: &[String], from: usize, tight: bool) -> usize {
        let mut i = from;
        if let Some((.., count)) = definition(&lines[i..]) {
            return i + count;
        }
        let start = i;
        let mut level = 0;
        while i < lines.len() {
            let line = lines[i].trim();
            if i > start && indent(&lines[i]) < 4 && !line.is_empty() {
                level = match line {
                    l if l.bytes().all(|b| b == b'=') => 1,
                    l if l.bytes().all(|b| b == b'-') => 2,
                    _ => 0,
                };
                if level > 0 {
                    break;
                }
            }
            let ends = self.interrupts(&lines[i]) || is_table(&lines[i], lines.get(i + 1));
            if i > start && ends || line.is_empty() {
                break;
            }
            i += 1;
        }
        let text: Vec<&str> = lines[start..i].iter().map(|l| l.trim_start()).collect();
        let text = text.join("\n");
        let text = text.trim_end();
        if level > 0 {
            self.heading(level, text);
            return i + 1;
        }
        if !text.is_empty() {
            let inner = self.inline(text);
            self.out.push_str(&match tight {
                true => inner + "\n",
                false => format!("<p>{inner}</p>\n"),
            });
        }
        i
    }

    /// The styles, links and pictures within a paragraph.
    fn inline(&mut self, text: &str) -> String {
        let mut parts: Vec<Part> = vec![];
        let mut brackets: Vec<Bracket> = vec![];
        let mut at = 0;
        while let Some(c) = text[at..].chars().next() {
            let rest = &text[at..];
            let after = &rest[c.len_utf8()..];
            let run = rest.len() - rest.trim_start_matches(c).len();
            let mut out = String::new();
            let mut taken = c.len_utf8();
            match c {
                '\\' => match after.chars().next() {
                    Some('\n') => {
                        out.push_str("<br>");
                        taken = 2;
                    }
                    Some(n) if n.is_ascii_punctuation() => {
                        if n == '&' {
                            out.push_str("&amp;");
                        } else {
                            escape(&mut out, n);
                        }
                        taken = 2;
                    }
                    _ => out.push('\\'),
                },
                '`' => {
                    let ticks = &rest[..run];
                    let mut end = None;
                    let mut from = run;
                    while let Some(i) = rest[from..].find(ticks) {
                        let i = from + i;
                        let long = rest[i..].len() - rest[i..].trim_start_matches('`').len();
                        if long == run {
                            end = Some(i);
                            break;
                        }
                        from = i + long;
                    }
                    taken = end.map_or(run, |i| i + run);
                    out = match end {
                        None => ticks.to_string(),
                        Some(i) => {
                            let code = rest[run..i].replace('\n', " ");
                            let inner = code.strip_prefix(' ').and_then(|c| c.strip_suffix(' '));
                            let inner = inner.filter(|_| !blank(&code)).unwrap_or(&code);
                            format!("<code>{}</code>", literal(inner))
                        }
                    };
                }
                '$' => match math(rest) {
                    Some((inner, length)) => {
                        out = literal(inner);
                        taken = length;
                    }
                    None => out.push('$'),
                },
                '<' => {
                    if let Some((address, length)) = bare_link(rest) {
                        let mail = !address.contains(':');
                        let scheme = if mail { "mailto:" } else { "" };
                        let shown = literal(address);
                        out = format!("<a href=\"{scheme}{shown}\">{shown}</a>");
                        taken = length;
                    } else if let Some(length) = tag(rest) {
                        out.push_str(&rest[..length]);
                        taken = length;
                    } else {
                        out.push_str("&lt;");
                    }
                }
                '&' => {
                    let end = after.find(';').map(|i| &after[..i]);
                    let entity = end.is_some_and(|name| {
                        let name = name.strip_prefix('#').unwrap_or(name);
                        !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric())
                    });
                    out.push_str(if entity { "&" } else { "&amp;" });
                }
                '!' if let Some((page, _, length)) = wiki(after) => {
                    out = format!("<img src=\"{}\">", unescape(page));
                    taken = length + 1;
                }
                '!' if after.starts_with('[') => {
                    brackets.push(Bracket {
                        part: parts.len(),
                        at: at + 2,
                        image: true,
                        dead: false,
                    });
                    out.push_str("![");
                    taken = 2;
                }
                '[' => {
                    if let Some((html, length)) = self.note_or_wiki(rest) {
                        out = html;
                        taken = length;
                    } else {
                        brackets.push(Bracket {
                            part: parts.len(),
                            at: at + 1,
                            image: false,
                            dead: false,
                        });
                        out.push('[');
                    }
                }
                ']' => {
                    out.push(']');
                    if let Some(b) = brackets.pop()
                        && !b.dead
                        && let Some((target, length)) = self.target(&text[b.at..at], after)
                    {
                        let inner = join(&mut parts, b.part + 1);
                        parts.truncate(b.part);
                        out = match b.image {
                            true => format!("<img src=\"{target}\">"),
                            false => format!("<a href=\"{target}\">{inner}</a>"),
                        };
                        taken += length;
                        if !b.image {
                            // No links within links.
                            brackets.iter_mut().for_each(|b| b.dead |= !b.image);
                        }
                    }
                }
                '*' | '_' | '~' | '^' | '"' | '\'' => {
                    let run = if matches!(c, '"' | '\'') { 1 } else { run };
                    let before = text[..at].chars().next_back().unwrap_or(' ');
                    let next = rest[run..].chars().next().unwrap_or(' ');
                    let mark = |c: char| {
                        c.is_ascii_punctuation() || (!c.is_alphanumeric() && !c.is_whitespace())
                    };
                    let left = !next.is_whitespace()
                        && (!mark(next) || before.is_whitespace() || mark(before));
                    let right = !before.is_whitespace()
                        && (!mark(before) || next.is_whitespace() || mark(next));
                    let (opens, closes) = match c {
                        '_' => (
                            left && (!right || mark(before)),
                            right && (!left || mark(next)),
                        ),
                        '"' | '\'' => (
                            left && (before.is_whitespace() || mark(before))
                                && !")]".contains(before),
                            right && (next.is_whitespace() || mark(next)),
                        ),
                        _ => (left, right),
                    };
                    parts.push(Part::Marks {
                        c,
                        left: run,
                        whole: run,
                        opens,
                        closes,
                        ends: String::new(),
                        starts: String::new(),
                    });
                    at += run;
                    continue;
                }
                '.' if after.starts_with("..") => {
                    out.push('…');
                    taken = 3;
                }
                '-' if run > 1 => {
                    let (long, short) = match run {
                        n if n % 3 == 0 => (n / 3, 0),
                        n if n % 2 == 0 => (0, n / 2),
                        n if n % 3 == 2 => ((n - 2) / 3, 1),
                        n => ((n - 4) / 3, 2),
                    };
                    out = "—".repeat(long) + &"–".repeat(short);
                    taken = run;
                }
                '\n' => {
                    let hard = text[..at].ends_with("  ");
                    if let Some(Part::Html(last)) = parts.last_mut() {
                        last.truncate(last.trim_end_matches(' ').len());
                    }
                    out.push_str(if hard { "<br>" } else { "\n" });
                }
                c => escape(&mut out, c),
            }
            match parts.last_mut() {
                // Brackets are found by their part.
                Some(Part::Html(last)) if !matches!(c, '[' | '!') && !last.ends_with('[') => {
                    last.push_str(&out)
                }
                _ => parts.push(Part::Html(out)),
            }
            at += taken;
        }
        join(&mut parts, 0)
    }

    /// `[^1]`, `[[page]]` or `[[page|text]]`, and how long it is.
    fn note_or_wiki(&mut self, text: &str) -> Option<(String, usize)> {
        if let Some(rest) = text.strip_prefix("[^") {
            let name = &rest[..rest.find(']')?];
            let known = self.notes.contains_key(name);
            let number = if known {
                self.number(name)
            } else {
                return None;
            };
            let id = literal(name).replace('"', "&quot;");
            let html = format!("<sup><a href=\"#{id}\">{number}</a></sup>");
            return Some((html, name.len() + 3));
        }
        let (page, shown, length) = wiki(text)?;
        let html = format!("<a href=\"{}\">{}</a>", unescape(page), literal(shown));
        Some((html, length))
    }

    /// Where a link goes: `after` its closing bracket, or by its label.
    fn target(&self, inner: &str, after: &str) -> Option<(String, usize)> {
        if let Some(rest) = after.strip_prefix('(')
            && let Some((target, rest)) = destination(rest.trim_start())
        {
            let title = rest.trim_start();
            let close = match title.chars().next() {
                Some(q @ ('"' | '\'')) if title.len() < rest.len() => Some(q),
                Some('(') if title.len() < rest.len() => Some(')'),
                _ => None,
            };
            let rest = match close {
                Some(q) => {
                    let mut escaped = false;
                    let end = title[1..].find(|c| {
                        let was = std::mem::take(&mut escaped);
                        escaped = c == '\\' && !was;
                        c == q && !was
                    });
                    end.map_or("", |i| &title[i + 2..])
                }
                None => title,
            };
            if let Some(rest) = rest.trim_start().strip_prefix(')') {
                return Some((target, after.len() - rest.len()));
            }
        }
        if let Some(rest) = after.strip_prefix('[')
            && let Some(end) = rest.find(']')
        {
            let name = if end == 0 { inner } else { &rest[..end] };
            return Some((self.links.get(&label(name))?.clone(), end + 2));
        }
        Some((self.links.get(&label(inner))?.clone(), 0))
    }
}

/// `[[page]]` or `[[page|text]]`: both parts, and how long it is.
fn wiki(text: &str) -> Option<(&str, &str, usize)> {
    let inner = text.strip_prefix("[[")?;
    let inner = &inner[..inner.find("]]")?];
    let (page, shown) = inner.split_once('|').unwrap_or((inner, inner));
    let fits = !page.is_empty() && !inner.contains(['[', '\n']);
    fits.then_some((page, shown, inner.len() + 4))
}

/// Whether blank lines part the blocks of a list item.
fn is_loose(lines: &[String]) -> bool {
    let (mut fenced, mut after_blank) = (false, false);
    // Where an inner list has its marks and its text: its blank lines are its own.
    let mut list = None;
    for line in lines.iter().skip_while(|l| blank(l)) {
        if blank(line) {
            after_blank = !fenced;
            continue;
        }
        let mark = item(line).filter(|_| !fenced).map(|i| (indent(line), i.3));
        if let Some((start, by)) = list
            && !fenced
            && indent(line) < by
        {
            match mark {
                Some(mark) if mark.0 >= start => list = Some(mark),
                _ if after_blank => return true,
                _ => {}
            }
        }
        if after_blank && list.is_none() {
            return true;
        }
        list = list.or(mark);
        fenced ^= fence(line).is_some();
        after_blank = false;
    }
    false
}

/// `$x$` or `$$x$$`: what is inside, and how long all of it is.
fn math(text: &str) -> Option<(&str, usize)> {
    let sign = if text.starts_with("$$") { "$$" } else { "$" };
    let rest = &text[sign.len()..];
    let end = rest.find(sign)?;
    let inner = &rest[..end];
    let next = rest[end + sign.len()..].chars().next();
    let price = next.is_some_and(|c| c.is_ascii_digit());
    let spaced = inner.starts_with(char::is_whitespace) || inner.ends_with(char::is_whitespace);
    let fits = sign.len() == 2 || !(spaced || price);
    (!inner.is_empty() && fits).then_some((inner, end + 2 * sign.len()))
}

/// `<https://address>` or `<name@host>`, without the brackets.
fn bare_link(text: &str) -> Option<(&str, usize)> {
    let end = text.find('>')?;
    let inner = &text[1..end];
    let scheme = inner.split_once(':').map_or("", |s| s.0);
    let word = |c: char| c.is_ascii_alphanumeric() || "+.-".contains(c);
    let web = scheme.len() > 1 && scheme.len() < 33 && scheme.chars().all(word);
    let mail = |(name, host): (&str, &str)| {
        let part = |c: char| c.is_ascii_alphanumeric() || ".!#$%&'*+/=?^_`{|}~-".contains(c);
        let host = !host.is_empty() && host.chars().all(|c| word(c) && c != '+');
        !name.is_empty() && name.chars().all(part) && host
    };
    let fits = !inner.contains(|c: char| c.is_whitespace() || c == '<');
    let link = fits && (web || inner.split_once('@').is_some_and(mail));
    link.then_some((inner, end + 1))
}

/// Pairs up the marks from part `from` on and puts everything together.
fn join(parts: &mut [Part], from: usize) -> String {
    for close in from..parts.len() {
        while let Part::Marks {
            c,
            left: l,
            whole: w,
            opens: o,
            closes: true,
            ..
        } = &parts[close]
        {
            let (c, count, whole, both) = (*c, *l, *w, *o);
            if count == 0 {
                break;
            }
            let fits = |p: &Part| match p {
                Part::Marks {
                    c: d,
                    left,
                    whole: w,
                    opens: true,
                    closes,
                    ..
                } => {
                    let odd = (both || *closes)
                        && (w + whole) % 3 == 0
                        && !(w % 3 == 0 && whole % 3 == 0);
                    let same = !matches!(c, '~' | '^') || (*left == count && *left < 3);
                    *d == c && *left > 0 && same && !(odd && matches!(c, '*' | '_'))
                }
                _ => false,
            };
            let Some(open) = (from..close).rev().find(|i| fits(&parts[*i])) else {
                break;
            };
            let Part::Marks { left: first, .. } = &parts[open] else {
                break;
            };
            let strong = *first > 1 && count > 1;
            let taken = if strong { 2 } else { 1 };
            let (start, end) = match (c, strong) {
                ('*' | '_', true) => ("<strong>", "</strong>"),
                ('*' | '_', false) => ("<em>", "</em>"),
                ('~', true) => ("<del>", "</del>"),
                ('~', false) => ("<sub>", "</sub>"),
                ('^', _) => ("<sup>", "</sup>"),
                ('"', _) => ("“", "”"),
                _ => ("‘", "’"),
            };
            // Marks between the two have found no partner.
            for part in &mut parts[open + 1..close] {
                if let Part::Marks { opens, .. } = part {
                    *opens = false;
                }
            }
            if let Part::Marks { left, starts, .. } = &mut parts[open] {
                *left -= taken;
                starts.insert_str(0, start);
            }
            if let Part::Marks { left, ends, .. } = &mut parts[close] {
                *left -= taken;
                ends.push_str(end);
            }
        }
    }
    let mut out = String::new();
    for part in &parts[from..] {
        match part {
            Part::Html(html) => out.push_str(html),
            Part::Marks {
                c,
                left,
                opens,
                ends,
                starts,
                ..
            } => {
                out.push_str(ends);
                let c = match c {
                    '\'' => '’',
                    '"' if *opens => '“',
                    '"' => '”',
                    c => *c,
                };
                out.extend(std::iter::repeat_n(c, *left));
                out.push_str(starts);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::html;

    #[test]
    fn markdown_becomes_html() {
        for (markdown, whole) in [
            (
                "a *b **c*** `<d>`",
                "<p>a <em>b <strong>c</strong></em> <code>&lt;d&gt;</code></p>",
            ),
            (
                "One\n===\n\n## Two {#two}",
                "<h1>One</h1>\n<h2 id=\"two\">Two</h2>",
            ),
            (
                "- a\n- b\n  1. c",
                "<ul>\n<li>a\n</li>\n<li>b\n<ol start=\"1\">\n<li>c\n</li>\n</ol>\n</li>\n</ul>",
            ),
            (
                "- [x] a\n\n- b",
                "<ul>\n<li>☑ <p>a</p>\n</li>\n<li><p>b</p>\n</li>\n</ul>",
            ),
            (
                "> a\nb\n\n---",
                "<blockquote>\n<p>a\nb</p>\n</blockquote>\n<hr>",
            ),
            ("```rust\n*a*\n```", "<pre><code>*a*\n</code></pre>"),
            (
                "|a|b|\n|-|-|\n|1|",
                "<table>\n<tr><th>a</th><th>b</th></tr>\n<tr><td>1</td><td></td></tr>\n</table>",
            ),
            (
                "[a](b \"c\") [d][e] ![f](g)\n\n[E]: <h i>",
                "<p><a href=\"b\">a</a> <a href=\"h i\">d</a> <img src=\"g\"></p>",
            ),
            (
                "a[^1]\n\n[^1]: b",
                "<p>a<sup><a href=\"#1\">1</a></sup></p>\n<div id=\"1\"><sup>1</sup>\n<p>b</p>\n</div>",
            ),
            ("\"It's\" -- $5 and $6...", "<p>“It’s” – $5 and $6…</p>"),
            (
                "---\ntitle: a\n---\n[[b|c]] <https://d.e>",
                "<p><a href=\"b\">c</a> <a href=\"https://d.e\">https://d.e</a></p>",
            ),
        ] {
            assert_eq!(html(markdown).trim_end(), whole, "{markdown}");
        }
    }

    #[test]
    fn anything_is_accepted() {
        let marks = [
            "[", "]", "(", ")", "*", "_", "`", "~", "<", ">", "!", "|", "-", "\n", " ", "\t", "$",
            "\"", "'", ":", "#", "1.", "é", "\\", "&", "=", "^", "a", "[^", "]:", "\n\n", "    ",
        ];
        let mut seed = 1u32;
        for _ in 0..20_000 {
            let mut text = String::new();
            for _ in 0..24 {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                text.push_str(marks[(seed >> 16) as usize % marks.len()]);
            }
            html(&text);
        }
    }

    #[test]
    fn deep_nesting_keeps_the_words() {
        for mark in [">", "> ", "- ", "1. ", "> - "] {
            let text = format!("before\n\n{}[word](to)\n\nafter", mark.repeat(5000));
            let html = html(&text);
            assert!(html.starts_with("<p>before</p>"), "{mark}");
            assert!(html.contains("<a href=\"to\">word</a>"), "{mark}");
            assert!(html.trim_end().ends_with("<p>after</p>"), "{mark}");
        }
    }
}
