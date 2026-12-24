//! CSS selectors over a parsed page: tags, #ids, .classes, [attributes],
//! " ", ">", "+", "~", ",", and :is(), :where(), :not(), :has(), :empty,
//! :root and the whole family of :nth-child().

use std::cell::Cell;

use crate::dom::{Dom, NONE};

/// Work one search may take: enough for any real page, and an end for those
/// made to keep us busy.
const STEPS: usize = 30_000_000;
const LONGEST: usize = 64;
const DEEPEST: usize = 8;

type Chain = Vec<Step>;

enum Test {
    /// "" for any.
    Tag(String),
    /// Name, operator (0 for "is there"), value, whether A and a are the same.
    Attr(String, u8, String, bool),
    /// a and b of an+b, counted from the end, only among the same tags.
    Nth(i64, i64, bool, bool),
    Is(Vec<Chain>, bool),
    Has(Vec<Chain>),
    /// The element that :has() looks from.
    Here,
    Empty,
    Root,
}

/// The tests of one element and how it relates to the one on its left.
struct Step {
    link: u8,
    tests: Vec<Test>,
}

#[derive(Clone, Copy)]
enum Fit {
    Yes,
    No,
    /// Nor can it for any element further left, or further up.
    NoneLeft,
    Never,
}

struct Search<'a> {
    dom: &'a Dom<'a>,
    top: u32,
    left: Cell<usize>,
}

impl Dom<'_> {
    fn search(&self, top: u32, selector: &str) -> impl Iterator<Item = u32> {
        let search = Search { dom: self, top, left: Cell::new(STEPS) };
        let chains = read(selector).unwrap_or_default();
        self.descendants(top).filter(move |i| search.any(*i, NONE, &chains))
    }

    /// Every match below `top` in document order. A faulty selector matches
    /// nothing.
    pub fn all(&self, top: u32, selector: &str) -> Vec<u32> {
        self.search(top, selector).collect()
    }

    pub fn one(&self, top: u32, selector: &str) -> Option<u32> {
        self.search(top, selector).next()
    }

    /// The squeezed text of the first match, or "".
    pub fn words(&self, top: u32, selector: &str) -> String {
        let found = self.one(top, selector);
        found.map_or(String::new(), |i| crate::util::squeeze(&self.text(i)))
    }

    /// An attribute of the first match, or "".
    pub fn value(&self, top: u32, selector: &str, name: &str) -> &str {
        let found = self.one(top, selector).and_then(|i| self.attr(i, name));
        found.unwrap_or("")
    }
}

impl Search<'_> {
    fn any(&self, i: u32, here: u32, chains: &[Chain]) -> bool {
        chains.iter().any(|c| matches!(self.fits(i, here, c), Fit::Yes))
    }

    /// Counts the work; false when it got too much.
    fn may(&self, work: usize) -> bool {
        self.left.set(self.left.get().saturating_sub(work));
        self.left.get() > 0
    }

    fn beside(&self, mut i: u32, back: bool) -> u32 {
        loop {
            let node = self.dom.node(i);
            i = if back { node.prev } else { node.next };
            if i == NONE || !self.may(1) || !self.dom.name(i).is_empty() {
                return i;
            }
        }
    }

    fn fits(&self, i: u32, here: u32, chain: &[Step]) -> Fit {
        let Some((step, rest)) = chain.split_last() else {
            return Fit::Yes;
        };
        let element = !self.dom.name(i).is_empty() && self.may(1);
        if !element || !step.tests.iter().all(|t| self.passes(i, here, t)) {
            return Fit::No;
        }
        if rest.is_empty() {
            return Fit::Yes;
        }
        let sideways = b"+~".contains(&step.link);
        let mut at = i;
        loop {
            at = if sideways { self.beside(at, true) } else { self.dom.node(at).parent };
            if at == NONE || at == self.top {
                return if sideways { Fit::NoneLeft } else { Fit::Never };
            }
            match (self.fits(at, here, rest), step.link) {
                (Fit::No, b' ' | b'~') | (Fit::NoneLeft, b' ') => {}
                (Fit::No | Fit::NoneLeft, b'>' | b'+') => return Fit::No,
                (fit, _) => return fit,
            }
        }
    }

    fn passes(&self, i: u32, here: u32, test: &Test) -> bool {
        let dom = self.dom;
        match test {
            Test::Tag(name) => name.is_empty() || dom.name(i).eq_ignore_ascii_case(name),
            Test::Attr(name, how, want, fold) => {
                let found = dom.attr(i, name).filter(|v| self.may((v.len() + dom.attrs(i).len()) / 8));
                let folded = found.filter(|_| *fold).map(str::to_ascii_lowercase);
                folded.as_deref().or(found).is_some_and(|v| match how {
                    0 => true,
                    b'~' | b'^' | b'$' | b'*' if want.is_empty() => false,
                    b'~' => v.split_ascii_whitespace().any(|w| w == want),
                    b'^' => v.starts_with(want.as_str()),
                    b'$' => v.ends_with(want.as_str()),
                    b'*' => v.contains(want.as_str()),
                    b'|' => v.strip_prefix(want.as_str()).is_some_and(|r| r.is_empty() || r.starts_with('-')),
                    _ => v == want,
                })
            }
            Test::Nth(a, b, back, same) => {
                let (mut at, mut count) = (self.beside(i, !back), 1);
                while at != NONE {
                    count += (!same || dom.name(at) == dom.name(i)) as i64;
                    at = self.beside(at, !back);
                }
                let over = count - b;
                if *a == 0 { over == 0 } else { over % a == 0 && over / a >= 0 }
            }
            Test::Is(chains, want) => self.any(i, here, chains) == *want,
            Test::Has(chains) => chains.iter().any(|chain| {
                let chain = std::slice::from_ref(chain);
                let below = |top: u32| dom.descendants(top).any(|at| self.may(1) && self.any(at, i, chain));
                if !b"+~".contains(&chain[0][1].link) {
                    return below(i);
                }
                let mut at = self.beside(i, false);
                while at != NONE && !self.any(at, i, chain) && !below(at) {
                    at = self.beside(at, false);
                }
                at != NONE
            }),
            Test::Here => i == here,
            Test::Empty => dom.children(i).all(|c| dom.name(c).is_empty() && dom.node(c).text.is_empty()),
            Test::Root => dom.node(dom.node(i).parent).parent == NONE,
        }
    }
}

/// A list of selectors, None when something in it is wrong.
fn read(text: &str) -> Option<Vec<Chain>> {
    let mut rest = text.trim_start();
    let chains = list(&mut rest, false, 0)?;
    rest.is_empty().then_some(chains)
}

/// Reads up to the end or a closing ")". In :has() each selector starts where
/// the element is.
fn list(rest: &mut &str, has: bool, depth: usize) -> Option<Vec<Chain>> {
    let mut chains = vec![];
    if depth > DEEPEST {
        return None;
    }
    loop {
        let mut chain: Chain = vec![];
        let mut link = b' ';
        if has {
            chain.push(Step { link, tests: vec![Test::Here] });
            link = combinator(rest);
        }
        loop {
            let tests = simple(rest, depth).filter(|t| !t.is_empty())?;
            chain.push(Step { link, tests });
            let before = rest.len();
            link = combinator(rest);
            if matches!(rest.as_bytes().first(), None | Some(b',' | b')')) {
                break;
            }
            if rest.len() == before || chain.len() > LONGEST {
                return None;
            }
        }
        if link != b' ' {
            return None;
        }
        chains.push(chain);
        match rest.strip_prefix(',') {
            Some(more) => *rest = more.trim_start(),
            None => return Some(chains),
        }
    }
}

fn combinator(rest: &mut &str) -> u8 {
    *rest = rest.trim_start();
    match rest.as_bytes().first() {
        Some(c @ (b'>' | b'+' | b'~')) => {
            *rest = rest[1..].trim_start();
            *c
        }
        _ => b' ',
    }
}

/// A name.
fn word(rest: &mut &str) -> Option<String> {
    let mut out = String::new();
    while let Some(c) = rest.chars().next() {
        if !c.is_ascii_alphanumeric() && !"-_\\".contains(c) && c < '\u{80}' {
            break;
        }
        out.push(letter(rest)?);
    }
    (!out.is_empty()).then_some(out)
}

/// The next letter, where \: and \3a mean ":".
fn letter(rest: &mut &str) -> Option<char> {
    let mut chars = rest.chars();
    let mut c = chars.next()?;
    if c == '\\' {
        let digits = chars.as_str().bytes().take(6).take_while(u8::is_ascii_hexdigit).count();
        if digits > 0 {
            let (code, after) = chars.as_str().split_at(digits);
            c = char::from_u32(u32::from_str_radix(code, 16).ok()?).unwrap_or('\u{fffd}');
            *rest = after.strip_prefix([' ', '\t', '\n']).unwrap_or(after);
            return Some(c);
        }
        c = chars.next()?;
    }
    *rest = chars.as_str();
    Some(c)
}

/// What stands between quotes, or a name.
fn value(rest: &mut &str) -> Option<String> {
    let Some(mark @ ('"' | '\'')) = rest.chars().next() else {
        return word(rest);
    };
    *rest = &rest[1..];
    let mut out = String::new();
    while !rest.starts_with(mark) {
        out.push(letter(rest)?);
    }
    *rest = &rest[1..];
    Some(out)
}

/// a and b of "odd", "3", "2n+1", "-n + 3".
fn steps(text: &str) -> Option<(i64, i64)> {
    let text: String = text.to_ascii_lowercase().split_ascii_whitespace().collect();
    match text.as_str() {
        "odd" => return Some((2, 1)),
        "even" => return Some((2, 0)),
        _ => {}
    }
    let number = |s: &str| s.parse::<i32>().ok().map(i64::from);
    let Some((a, b)) = text.split_once('n') else {
        return Some((0, number(&text)?));
    };
    let a = match a {
        "" | "+" => 1,
        "-" => -1,
        _ => number(a)?,
    };
    Some((a, if b.is_empty() { 0 } else { number(b)? }))
}

/// The tests in front of the next space or combinator.
fn simple(rest: &mut &str, depth: usize) -> Option<Vec<Test>> {
    let mut tests = vec![];
    loop {
        let Some(c) = rest.chars().next() else {
            return Some(tests);
        };
        if tests.is_empty() && (c.is_ascii_alphanumeric() || c >= '\u{80}' || "_\\-".contains(c)) {
            tests.push(Test::Tag(word(rest)?));
            continue;
        }
        if !"*#.[:".contains(c) {
            return Some(tests);
        }
        *rest = &rest[1..];
        match c {
            '*' => tests.push(Test::Tag(String::new())),
            '#' => tests.push(Test::Attr("id".into(), b'=', word(rest)?, false)),
            '.' => tests.push(Test::Attr("class".into(), b'~', word(rest)?, false)),
            '[' => {
                *rest = rest.trim_start();
                let name = word(rest)?;
                *rest = rest.trim_start();
                let (mut how, mut want, mut fold) = (0, String::new(), false);
                if !rest.starts_with(']') {
                    how = rest.as_bytes()[0];
                    let sign = if how == b'=' { 1 } else { 2 };
                    if !b"=~^$*|".contains(&how) || !rest[..sign].ends_with('=') {
                        return None;
                    }
                    *rest = rest[sign..].trim_start();
                    want = value(rest)?;
                    *rest = rest.trim_start();
                    if let Some(after) = rest.strip_prefix(['i', 'I', 's', 'S']) {
                        fold = rest.starts_with(['i', 'I']);
                        *rest = after.trim_start();
                    }
                    if fold {
                        want.make_ascii_lowercase();
                    }
                }
                *rest = rest.strip_prefix(']')?;
                tests.push(Test::Attr(name, how, want, fold));
            }
            _ => {
                let name = word(rest)?.to_ascii_lowercase();
                let same = name.ends_with("of-type");
                let back = name.contains("last");
                match name.as_str() {
                    "first-child" | "last-child" | "first-of-type" | "last-of-type" => {
                        tests.push(Test::Nth(0, 1, back, same));
                    }
                    "only-child" | "only-of-type" => {
                        tests.extend([Test::Nth(0, 1, false, same), Test::Nth(0, 1, true, same)]);
                    }
                    "empty" => tests.push(Test::Empty),
                    "root" => tests.push(Test::Root),
                    _ => {
                        *rest = rest.strip_prefix('(')?.trim_start();
                        if name.starts_with("nth-") {
                            let end = rest.find(')')?;
                            let (a, b) = steps(&rest[..end])?;
                            tests.push(match name.as_str() {
                                "nth-child" | "nth-last-child" | "nth-of-type" | "nth-last-of-type" => {
                                    Test::Nth(a, b, back, same)
                                }
                                _ => return None,
                            });
                            *rest = &rest[end..];
                        } else {
                            let inside = list(rest, name == "has", depth + 1)?;
                            tests.push(match name.as_str() {
                                "is" | "where" => Test::Is(inside, true),
                                "not" => Test::Is(inside, false),
                                "has" => Test::Has(inside),
                                _ => return None,
                            });
                        }
                        *rest = rest.strip_prefix(')')?;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::dom;

    #[test]
    fn selectors() {
        let page = dom::parse(
            "<div id=a class='x y'><p>1<p class=z>2<a href='http://q/1' rel=next>l</a></div>
             <div class=x><ul><li>3<li>4<li>5</ul><p data-n=6>6</p></div>",
        );
        for (selector, want) in [
            ("#a p", "1|2l"),
            ("div.x.y > p.z", "2l"),
            ("p:not(.z)", "1|6"),
            ("li:nth-child(2), li:last-child", "4|5"),
            ("li + li", "4|5"),
            ("ul ~ p", "6"),
            ("a[href^=\"http://\"][rel]", "l"),
            ("[data-n='6']", "6"),
            (".x a[href*=q]", "l"),
            ("body > *", "12l|3456"),
            ("li:nth-child( 2n + 1 )", "3|5"),
            ("li:nth-last-child(-n+2)", "4|5"),
            ("p:last-of-type, p:only-of-type", "2l|6"),
            ("p:only-child, a:only-child", "l"),
            ("div:has(> ul)", "3456"),
            ("p:has(+ p), ul:has(~ p li)", "1"),
            ("div:not(:has(li), .q) :is(p.z, a)", "2l|l"),
            ("[REL=NEXT i], [class~='']", ""),
            ("[rel='NEXT' i]", "l"),
            ("#\\61  .\\7a", "2l"),
            ("html:root > body div:empty", ""),
            ("li ~ li li", ""),
            ("p >", ""),
            ("p:not(", ""),
            ("*p", ""),
            ("[", ""),
        ] {
            let texts = page.all(0, selector).into_iter().map(|i| page.text(i));
            let texts: Vec<_> = texts.map(|t| crate::util::squeeze(&t)).collect();
            assert_eq!(texts.join("|"), want, "{selector}");
        }
        assert_eq!(page.value(0, "a", "href"), "http://q/1");
        let deep = format!("{}<b>", "<i><u>".repeat(100));
        let wide = "<p>".repeat(30_000);
        assert!(dom::parse(&deep).all(0, &format!("{}b", "s i u ".repeat(20))).is_empty());
        assert!(dom::parse(&wide).all(0, "p:nth-last-child(2n) ~ p:has(~ b)").is_empty());
    }
}
