//! Regular expressions for searches and rules, in the form people know from
//! PCRE. It tries one way after another, and gives up when that takes too long.

/// Instructions a pattern may grow to by its repetitions.
const SIZE: usize = 5000;
/// Steps for one text: a base and some for each byte.
const STEPS: usize = 100_000;
/// Places to go back to that one search may remember.
const WAYS: usize = 1 << 20;

#[derive(Debug)]
pub struct Regex {
    code: Vec<Op>,
    slots: usize,
    /// It can only begin where a line does.
    line: bool,
}

/// What to do when a way leads nowhere: try another, or put a slot back.
enum Back {
    Way(usize, usize),
    Slot(usize, usize),
}

#[derive(Clone, Debug)]
enum Op {
    Char(char),
    /// The same letter in capitals counts too.
    Fold(char),
    /// Every character but a line break.
    Any,
    Set(Box<Set>),
    /// Try the first way, then the other.
    Split(usize, usize),
    Jump(usize),
    /// Remembers the place in a slot.
    Save(usize),
    /// Whether the place is still (or no longer) the one in a slot.
    Same(usize, bool),
    /// The text between two slots once more.
    Again(usize, bool),
    Start,
    End,
    LineStart,
    LineEnd,
    Edge(bool),
    /// The code up to there must (or must not) fit here, or right before here,
    /// which a slot remembers.
    Look {
        end: usize,
        not: bool,
        behind: Option<usize>,
    },
    /// The code up to there keeps its first way.
    Once(usize),
    Done,
}

#[derive(Clone, Debug, Default)]
struct Set {
    not: bool,
    fold: bool,
    ranges: Vec<(char, char)>,
    kinds: Vec<(char, bool)>,
}

impl Set {
    fn has(&self, c: char) -> bool {
        let one = |c: char| {
            self.ranges.iter().any(|r| r.0 <= c && c <= r.1) || self.kinds.iter().any(|k| is(k.0, c) == k.1)
        };
        let mut found = one(c);
        if !found && self.fold {
            found = c.to_lowercase().any(one) || c.to_uppercase().any(one);
        }
        found != self.not
    }
}

/// Whether a character is of the kind an escape names.
fn is(kind: char, c: char) -> bool {
    match kind {
        'd' => c.is_ascii_digit(),
        'w' => word(c),
        's' => c.is_ascii_whitespace() || c == '\u{b}',
        'h' => c == ' ' || c == '\t' || c == '\u{a0}',
        'v' | 'R' => matches!(c, '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'),
        'L' => c.is_alphabetic(),
        'U' => c.is_uppercase(),
        'l' => c.is_lowercase(),
        'N' => c.is_numeric(),
        'P' => c.is_ascii_punctuation() || matches!(c, '\u{a1}'..='\u{bf}' | '\u{2010}'..='\u{2027}'),
        'Z' => c.is_whitespace(),
        'x' => c.is_ascii_hexdigit(),
        _ => c.is_control(),
    }
}

fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn fold(c: char) -> char {
    if c.is_ascii() { c.to_ascii_lowercase() } else { c.to_lowercase().next().unwrap_or(c) }
}

struct Parser<'a> {
    from: std::iter::Peekable<std::str::Chars<'a>>,
    code: Vec<Op>,
    slots: usize,
    /// Names and first slots of the groups.
    groups: Vec<(String, usize)>,
    fold: bool,
    lines: bool,
    dots: bool,
    depth: usize,
}

impl Regex {
    /// Reads "/pattern/flags".
    pub fn delimited(text: &str) -> Option<Regex> {
        let (pattern, flags) = text.strip_prefix('/')?.rsplit_once('/')?;
        let pattern = pattern.replace("\\/", "\0");
        (!pattern.contains('/')).then(|| Regex::new(&pattern.replace('\0', "/"), flags))?
    }

    pub fn new(pattern: &str, flags: &str) -> Option<Regex> {
        let has = |f: char| flags.contains(f);
        let from = pattern.chars().peekable();
        let (fold, lines, dots) = (has('i'), has('m'), has('s'));
        let mut p = Parser { from, code: vec![], slots: 0, groups: vec![], fold, lines, dots, depth: 0 };
        p.any()?;
        if p.from.next().is_some() {
            return None;
        }
        p.code.push(Op::Done);
        let line =
            pattern.starts_with(".*") && matches!(p.code[..], [Op::Split(1, _), Op::Save(_), Op::Any, ..]);
        Some(Regex { line, slots: p.slots, code: p.code })
    }

    /// Whether it fits somewhere in the text. `budget` is for many texts together.
    pub fn fits(&self, text: &str, budget: &mut usize) -> bool {
        let most = (STEPS + text.len() * 50).min(*budget);
        let mut left = most;
        let found = self.search(text, &mut left);
        *budget -= most - left;
        found
    }

    fn search(&self, text: &str, left: &mut usize) -> bool {
        let mut slots = vec![usize::MAX; self.slots];
        let mut at = 0;
        loop {
            if self.run((0, at), text, &mut slots, &mut vec![], left).is_some() {
                return true;
            }
            let rest = &text[at..];
            at += match rest.chars().next() {
                _ if *left == 0 => return false,
                None => return false,
                Some(_) if self.line => match rest.find('\n') {
                    Some(n) => n + 1,
                    None => return false,
                },
                Some(c) => c.len_utf8(),
            };
        }
    }

    /// Runs the code from `pc` and says where it ended.
    fn run(
        &self,
        (mut pc, mut at): (usize, usize),
        text: &str,
        slots: &mut [usize],
        back: &mut Vec<Back>,
        left: &mut usize,
    ) -> Option<usize> {
        // What is below belongs to somebody else.
        let floor = back.len();
        loop {
            if back.len() > WAYS {
                *left = 0;
            }
            if *left == 0 {
                return None;
            }
            *left -= 1;
            let next = text[at..].chars().next();
            let before = || text[..at].chars().next_back();
            let one = |ok: bool| if ok { next.map(char::len_utf8) } else { None };
            let here = |ok: bool| if ok { Some(0) } else { None };
            let go = match &self.code[pc] {
                Op::Char(c) => one(next == Some(*c)),
                Op::Fold(c) => one(next.is_some_and(|n| fold(n) == *c)),
                Op::Any => one(next != Some('\n')),
                Op::Set(set) => one(next.is_some_and(|c| set.has(c))),
                Op::Split(a, b) => {
                    back.push(Back::Way(*b, at));
                    pc = *a;
                    continue;
                }
                Op::Jump(to) => {
                    pc = *to;
                    continue;
                }
                Op::Save(slot) => {
                    back.push(Back::Slot(*slot, slots[*slot]));
                    slots[*slot] = at;
                    Some(0)
                }
                Op::Same(slot, yes) => here((slots[*slot] == at) == *yes),
                Op::Again(slot, fold) => {
                    let (from, to) = (slots[*slot], slots[slot + 1]);
                    match text.get(from..to) {
                        None => None,
                        Some(part) => match text.get(at..at + part.len()) {
                            Some(t) if t == part || *fold && t.eq_ignore_ascii_case(part) => Some(part.len()),
                            _ => None,
                        },
                    }
                }
                Op::Start => here(at == 0),
                Op::End => here(at == text.len() || &text[at..] == "\n"),
                Op::LineStart => here(at == 0 || before() == Some('\n')),
                Op::LineEnd => here(next.is_none_or(|c| c == '\n')),
                Op::Edge(yes) => here((before().is_some_and(word) != next.is_some_and(word)) == *yes),
                Op::Look { end, not, behind } => {
                    let found = match behind {
                        None => self.run((pc + 1, at), text, slots, back, left).is_some(),
                        Some(slot) => {
                            slots[*slot] = at;
                            let mut starts = (0..=at).rev().filter(|i| text.is_char_boundary(*i));
                            starts.any(|i| {
                                *left > 0 && self.run((pc + 1, i), text, slots, back, left).is_some()
                            })
                        }
                    };
                    if found != *not {
                        pc = *end;
                        continue;
                    }
                    None
                }
                Op::Once(end) => match self.run((pc + 1, at), text, slots, back, left) {
                    Some(to) => {
                        (pc, at) = (*end, to);
                        continue;
                    }
                    None => None,
                },
                Op::Done => {
                    // No other way in there counts any more. What its groups
                    // held before does, once a way from before is tried.
                    let inner = back.split_off(floor);
                    back.extend(inner.into_iter().filter(|b| matches!(b, Back::Slot(..))));
                    return Some(at);
                }
            };
            if let Some(n) = go {
                pc += 1;
                at += n;
                continue;
            }
            loop {
                if back.len() == floor {
                    return None;
                }
                match back.pop()? {
                    Back::Way(p, a) => {
                        (pc, at) = (p, a);
                        break;
                    }
                    Back::Slot(slot, old) => slots[slot] = old,
                }
            }
        }
    }
}

impl Parser<'_> {
    fn eat(&mut self, c: char) -> bool {
        self.from.next_if_eq(&c).is_some()
    }

    /// Alternatives: a|b|c
    fn any(&mut self) -> Option<()> {
        self.depth += 1;
        if self.depth > 50 {
            return None;
        }
        let (fold, lines, dots) = (self.fold, self.lines, self.dots);
        let mut ends = vec![];
        loop {
            let from = self.code.len();
            self.all()?;
            if !self.eat('|') {
                break;
            }
            self.insert(from, Op::Split(from + 1, self.code.len() + 2));
            ends.push(self.code.len());
            self.code.push(Op::Jump(0));
        }
        let end = self.code.len();
        ends.into_iter().for_each(|i| self.code[i] = Op::Jump(end));
        (self.fold, self.lines, self.dots) = (fold, lines, dots);
        self.depth -= 1;
        (self.code.len() < SIZE).then_some(())
    }

    /// Puts one instruction in front of others and corrects their targets.
    fn insert(&mut self, at: usize, op: Op) {
        for old in &mut self.code[at..] {
            shift(old, 1);
        }
        self.code.insert(at, op);
    }

    fn all(&mut self) -> Option<()> {
        while let Some(c) = self.from.next_if(|c| *c != '|' && *c != ')') {
            let from = self.code.len();
            self.one(c)?;
            self.repeat(from)?;
            if self.code.len() > SIZE {
                return None;
            }
        }
        Some(())
    }

    /// What stands behind an item: *, +, ?, {2,3}
    fn repeat(&mut self, from: usize) -> Option<()> {
        let (min, max) = match self.from.peek() {
            Some('*') => (0, None),
            Some('+') => (1, None),
            Some('?') => (0, Some(1)),
            Some('{') => match self.counts() {
                Some(counts) => counts,
                None => return Some(()),
            },
            _ => return Some(()),
        };
        self.from.next();
        if from == self.code.len() || max.is_some_and(|m| m < min) || min > 1000 {
            return None;
        }
        let (lazy, once) = (self.eat('?'), self.eat('+'));
        let item: Vec<Op> = self.code.drain(from..).collect();
        if once {
            self.code.push(Op::Once(0));
        }
        let copy = |p: &mut Self| {
            let by = p.code.len() - from;
            p.code.extend(item.iter().cloned().map(|mut op| {
                shift(&mut op, by);
                op
            }));
            (p.code.len() < SIZE).then_some(())
        };
        for _ in 0..min {
            copy(self)?;
        }
        let way = |a, b| if lazy { Op::Split(b, a) } else { Op::Split(a, b) };
        match max {
            None => {
                let (start, slot) = (self.code.len(), self.slots(1));
                self.code.extend([Op::Jump(0), Op::Save(slot)]);
                copy(self)?;
                self.code.extend([Op::Same(slot, false), Op::Jump(start)]);
                self.code[start] = way(start + 1, self.code.len());
            }
            Some(max) => {
                let mut ways = vec![];
                for _ in min..max {
                    ways.push(self.code.len());
                    self.code.push(Op::Jump(0));
                    copy(self)?;
                }
                let end = self.code.len();
                ways.into_iter().for_each(|i| self.code[i] = way(i + 1, end));
            }
        }
        if once {
            self.code.push(Op::Done);
            self.code[from] = Op::Once(self.code.len());
        }
        Some(())
    }

    /// {2}, {2,} or {2,3}; anything else means itself. Stops before the "}".
    fn counts(&mut self) -> Option<(usize, Option<usize>)> {
        let ahead: String = self.from.clone().skip(1).take_while(|c| *c != '}').collect();
        let closed = self.from.clone().nth(ahead.chars().count() + 1) == Some('}');
        let (min, max) = ahead.split_once(',').unwrap_or((&ahead, &ahead));
        let counts = (min.parse().ok()?, if max.is_empty() { None } else { Some(max.parse().ok()?) });
        if !closed || counts.1.is_some_and(|m: usize| m > 1000) {
            return None;
        }
        self.from.nth(ahead.chars().count());
        Some(counts)
    }

    fn char(&mut self, c: char) {
        let both = self.fold && (c.is_alphabetic());
        self.code.push(if both { Op::Fold(fold(c)) } else { Op::Char(c) });
    }

    fn one(&mut self, c: char) -> Option<()> {
        match c {
            '.' if self.dots => self.set(Set { not: true, ..Set::default() }),
            '.' => self.code.push(Op::Any),
            '^' => self.code.push(if self.lines { Op::LineStart } else { Op::Start }),
            '$' => self.code.push(if self.lines { Op::LineEnd } else { Op::End }),
            '[' => {
                let set = self.class()?;
                self.set(set);
            }
            '(' => return self.group(),
            '*' | '+' | '?' => return None,
            '\\' => return self.escape(),
            c => self.char(c),
        }
        Some(())
    }

    fn set(&mut self, set: Set) {
        self.code.push(Op::Set(Box::new(set)));
    }

    fn escape(&mut self) -> Option<()> {
        match self.from.next()? {
            'b' => self.code.push(Op::Edge(true)),
            'B' => self.code.push(Op::Edge(false)),
            'A' => self.code.push(Op::Start),
            'z' | 'Z' => self.code.push(Op::End),
            'Q' => {
                while let Some(c) = self.from.next() {
                    if c == '\\' && self.eat('E') {
                        break;
                    }
                    self.char(c);
                }
            }
            'E' => {}
            c @ '1'..='9' => {
                let slot = self.groups.get(c as usize - '1' as usize)?.1;
                self.code.push(Op::Again(slot, self.fold));
            }
            'k' => {
                let end = match self.from.next()? {
                    '<' => '>',
                    '{' => '}',
                    '\'' => '\'',
                    _ => return None,
                };
                let name = self.until(end)?;
                let slot = self.groups.iter().find(|g| g.0 == name)?.1;
                self.code.push(Op::Again(slot, self.fold));
            }
            c => match self.kind(c)? {
                Ok(kind) => self.set(Set { kinds: vec![kind], ..Set::default() }),
                Err(c) => self.char(c),
            },
        }
        Some(())
    }

    /// Hands out new slots.
    fn slots(&mut self, n: usize) -> usize {
        self.slots += n;
        self.slots - n
    }

    fn until(&mut self, end: char) -> Option<String> {
        let mut out = String::new();
        loop {
            match self.from.next()? {
                c if c == end => return Some(out),
                c => out.push(c),
            }
        }
    }

    /// An escape inside or outside of brackets: a kind of character, or one.
    fn kind(&mut self, c: char) -> Option<Result<(char, bool), char>> {
        Some(match c {
            'd' | 'w' | 's' | 'h' | 'v' | 'R' => Ok((c, true)),
            'D' | 'W' | 'S' | 'H' | 'V' => Ok((c.to_ascii_lowercase(), false)),
            'p' | 'P' => {
                let name = if self.eat('{') { self.until('}')? } else { self.from.next()?.to_string() };
                let (name, not) = name.strip_prefix('^').map_or((&*name, false), |n| (n, true));
                let kind = match name {
                    "L" | "L&" => 'L',
                    "Lu" => 'U',
                    "Ll" => 'l',
                    "N" | "Nd" => 'N',
                    "P" | "Po" | "Pd" => 'P',
                    "Z" | "Zs" => 'Z',
                    "Xwd" => 'w',
                    "Xsp" | "Xps" => 's',
                    "C" | "Cc" => 'C',
                    _ => return None,
                };
                Ok((kind, (c == 'p') != not))
            }
            'n' => Err('\n'),
            'r' => Err('\r'),
            't' => Err('\t'),
            'f' => Err('\u{c}'),
            'e' => Err('\u{1b}'),
            '0' => Err('\0'),
            'x' => {
                let mut digits = String::new();
                if self.eat('{') {
                    digits = self.until('}')?;
                } else {
                    while digits.len() < 2
                        && let Some(d) = self.from.next_if(char::is_ascii_hexdigit)
                    {
                        digits.push(d);
                    }
                }
                Err(char::from_u32(u32::from_str_radix(&digits, 16).ok()?)?)
            }
            c if c.is_ascii_alphanumeric() => return None,
            c => Err(c),
        })
    }

    /// What stands in brackets: [^a-z\d[:space:]]
    fn class(&mut self) -> Option<Set> {
        let mut set = Set { not: self.eat('^'), fold: self.fold, ..Set::default() };
        let mut first = true;
        loop {
            let c = self.from.next()?;
            if c == ']' && !first {
                return Some(set);
            }
            first = false;
            let from = match c {
                '[' if self.from.peek() == Some(&':') => {
                    let ahead: String =
                        self.from.clone().skip(1).take_while(|c| c.is_ascii_lowercase()).collect();
                    let kind = match ahead.as_str() {
                        "alpha" => 'L',
                        "digit" => 'd',
                        "alnum" | "word" => 'w',
                        "space" => 's',
                        "blank" => 'h',
                        "upper" => 'U',
                        "lower" => 'l',
                        "punct" => 'P',
                        "xdigit" => 'x',
                        _ => return None,
                    };
                    set.kinds.push((kind, true));
                    self.from.nth(ahead.len());
                    (self.eat(':') && self.eat(']')).then_some(())?;
                    continue;
                }
                '\\' => match self.from.next()? {
                    'b' => '\u{8}',
                    e => match self.kind(e)? {
                        Ok(kind) => {
                            set.kinds.push(kind);
                            continue;
                        }
                        Err(c) => c,
                    },
                },
                c => c,
            };
            let mut to = from;
            let mut ahead = self.from.clone();
            if ahead.next() == Some('-') && ahead.next().is_some_and(|c| c != ']') {
                self.from.next();
                to = match self.from.next()? {
                    '\\' => {
                        let e = self.from.next()?;
                        self.kind(e)?.err()?
                    }
                    c => c,
                };
                if to < from {
                    return None;
                }
            }
            set.ranges.push((from, to));
        }
    }

    fn group(&mut self) -> Option<()> {
        let mut name = String::new();
        if self.eat('?') {
            match self.from.next()? {
                ':' => {
                    self.any()?;
                    return self.eat(')').then_some(());
                }
                '=' => return self.aside(|end| Op::Look { end, not: false, behind: None }),
                '!' => return self.aside(|end| Op::Look { end, not: true, behind: None }),
                '>' => return self.aside(Op::Once),
                '<' if matches!(self.from.peek(), Some('=' | '!')) => {
                    let (not, slot) = (self.from.next() == Some('!'), self.slots(1));
                    return self.aside(|end| Op::Look { end, not, behind: Some(slot) });
                }
                '#' => return self.until(')').map(|_| ()),
                'P' if self.eat('<') => name = self.until('>')?,
                '<' => name = self.until('>')?,
                '\'' => name = self.until('\'')?,
                c => return self.flags(c),
            }
        }
        let slot = self.slots(2);
        self.groups.push((name, slot));
        self.code.push(Op::Save(slot));
        self.any()?;
        self.code.push(Op::Save(slot + 1));
        self.eat(')').then_some(())
    }

    /// A group that is tried on its own.
    fn aside(&mut self, op: impl Fn(usize) -> Op) -> Option<()> {
        let from = self.code.len();
        self.code.push(Op::Jump(0));
        self.any()?;
        if let Op::Look { behind: Some(slot), .. } = op(0) {
            self.code.push(Op::Same(slot, true));
        }
        self.code.push(Op::Done);
        self.code[from] = op(self.code.len());
        self.eat(')').then_some(())
    }

    /// (?i) for the rest of the group, (?i:…) for its own.
    fn flags(&mut self, mut c: char) -> Option<()> {
        let (old, mut on) = ((self.fold, self.lines, self.dots), true);
        loop {
            match c {
                '-' => on = false,
                'i' => self.fold = on,
                'm' => self.lines = on,
                's' => self.dots = on,
                ')' => return Some(()),
                ':' => break,
                _ => return None,
            }
            c = self.from.next()?;
        }
        self.any()?;
        (self.fold, self.lines, self.dots) = old;
        self.eat(')').then_some(())
    }
}

/// Corrects the targets of code that moved.
fn shift(op: &mut Op, by: usize) {
    match op {
        Op::Split(a, b) => (*a, *b) = (*a + by, *b + by),
        Op::Jump(to) | Op::Look { end: to, .. } | Op::Once(to) => *to += by,
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns() {
        for (pattern, yes, no) in [
            ("/^Lo+k$/", "Look", "Looks"),
            ("/look/i", "OUTLOOK", "lok"),
            ("/ÜBER/i", "darüber", "uber"),
            ("/a|bc|d$/", "xbcx", "xbx"),
            ("/^(a|b)*c$/", "ababc", "abdc"),
            ("/^(?:ab){2,3}$/", "ababab", "ab"),
            ("/^a{2}b{0,1}$/", "aab", "aabb"),
            ("/x{,2}/", "x{,2}", "xx"),
            ("/\\bcat\\b/", "a cat.", "concat"),
            ("/[^\\d\\s-]{3}/", "1 abc", "12-3 a"),
            ("/[]a-c]+z/", "]bz", "dz"),
            ("/[[:upper:]]\\p{Ll}+/", "x Ab", "AB"),
            ("/foo(?=bar)/", "foobar", "foobaz"),
            ("/foo(?!bar)/", "foobaz", "foobar"),
            ("/(?<=\\$)\\d+/", "a $5", "a 5"),
            ("/(?<!\\$)\\b\\d+/", "a 5", "a $5"),
            ("/(\\w)\\1/", "aabc", "abab"),
            ("/(?<q>['\"]).*?\\k<q>/", "x 'y'", "x 'y\""),
            ("/^b$/m", "a\nb\nc", "a\nbc"),
            ("/a.b/", "a-b", "a\nb"),
            ("/a.b/s", "a\nb", "ab"),
            ("/(?i)AB(?-i)c/", "abc", "abC"),
            ("/(?i:a)b/", "Ab", "AB"),
            ("/a++b/", "aab", "b"),
            ("/a?+a/", "aa", "a"),
            ("/(?>a|ab)c/", "ac", "abc"),
            ("/(?<=a|ab)c/", "abc", "bc"),
            ("/(a+)(b)\\2\\1/", "aabbaa", "aabcaa"),
            ("/\\Qa.b\\E$/", "a.b", "axb"),
            ("/a\\/b\\.c/", "a/b.c", "a/bxc"),
            ("/\\x41\\x{fc}/", "Aü", "Au"),
            ("/.*foo/", "a\nb foo", "fo"),
            // What a group held in there is forgotten with the way that led in.
            ("/(?:(?=(a))ab|a)\\1c/", "abac", "aac"),
            ("/(?:(?>(a))b|a)\\1c/", "abac", "aac"),
            ("/(?=(a))\\1{2}/", "aa", "ab"),
        ] {
            let re = Regex::delimited(pattern).unwrap_or_else(|| panic!("{pattern}"));
            assert!(re.fits(yes, &mut 1000), "{pattern} should fit {yes:?}");
            assert!(!re.fits(no, &mut 1000), "{pattern} should not fit {no:?}");
        }
    }

    #[test]
    fn hostile() {
        for bad in [
            "/(/", "/)/", "/*a/", "/[a/", "/a{2,1}/", "/\\1/", "/(?<n/", "/a", "//x/", "/\\/", "/[z-a]/",
            "/\\q/",
        ] {
            assert!(Regex::delimited(bad).is_none(), "{bad}");
        }
        assert!(Regex::delimited(&format!("/{}/", "(".repeat(10_000))).is_none());
        assert!(Regex::delimited("/((((a{99}){99}){99}){99})/").is_none());
        let start = std::time::Instant::now();
        for (pattern, letter) in [("/^(a+)+$/", "a"), ("/(a*)*b/", "a"), ("/(a+a+)+y/", "a"), ("/.*x/", "a")]
        {
            let mut budget = 5_000_000;
            assert!(!Regex::delimited(pattern).unwrap().fits(&(letter.repeat(50_000) + "!"), &mut budget));
            assert!(budget > 0);
        }
        assert!(start.elapsed().as_secs() < 5);
        assert!(Regex::delimited("/(a*)*b/").unwrap().fits("aaab", &mut 1000));
        assert!(Regex::delimited("/^(|a)+$/").unwrap().fits("aa", &mut 1000));
        assert!(!Regex::delimited("/a/").unwrap().fits("a", &mut 0));
    }
}
