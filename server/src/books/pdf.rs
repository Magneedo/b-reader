//! A glance into a PDF: what it says about itself, and its first page where
//! that is a single picture, as in scans and with many covers.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::File;

use anyhow::{Context, Result, bail};
use miniz_oxide::inflate;

use super::edit::{Change, description, parts};
use super::extract::{Found, codes, part, people, some, writers};
use crate::{dom, text};

#[derive(Clone, Debug, PartialEq)]
enum Thing {
    None,
    Number(f64),
    Text(Vec<u8>),
    Name(String),
    List(Vec<Thing>),
    Dict(Vec<(String, Thing)>),
    /// Another object, by its number.
    Ref(u32),
}
use Thing::*;

impl Thing {
    fn get(&self, name: &str) -> &Thing {
        let Dict(all) = self else { return &None };
        all.iter().find(|a| a.0 == name).map_or(&None, |a| &a.1)
    }

    fn number(&self) -> Option<u64> {
        match self {
            Number(n) if *n >= 0.0 => Some(*n as u64),
            _ => Option::None,
        }
    }

    fn is(&self, name: &str) -> bool {
        matches!(self, Name(n) if n == name)
    }

    fn list(&self) -> &[Thing] {
        if let List(all) = self { all } else { std::slice::from_ref(self) }
    }
}

// ---------------------------------------------------------------- the words

struct Words<'a> {
    d: &'a [u8],
    at: usize,
}

fn blank(b: u8) -> bool {
    matches!(b, 0 | 9 | 10 | 12 | 13 | 32)
}

impl Words<'_> {
    fn peek(&self) -> Option<u8> {
        self.d.get(self.at).copied()
    }

    fn skip(&mut self) {
        while let Some(b) = self.peek() {
            if b == b'%' {
                while self.peek().is_some_and(|b| b != b'\n' && b != b'\r') {
                    self.at += 1;
                }
            } else if blank(b) {
                self.at += 1;
            } else {
                break;
            }
        }
    }

    /// Letters up to the next blank or bracket.
    fn word(&mut self) -> &[u8] {
        let from = self.at;
        while self.peek().is_some_and(|b| !blank(b) && !b"()<>[]{}/%".contains(&b)) {
            self.at += 1;
        }
        self.d.get(from..self.at).unwrap_or_default()
    }

    fn eat(&mut self, mark: &[u8]) -> bool {
        self.skip();
        let there = self.d[self.at.min(self.d.len())..].starts_with(mark);
        if there {
            self.at += mark.len();
        }
        there
    }

    fn whole(&mut self) -> Option<u64> {
        self.skip();
        std::str::from_utf8(self.word()).ok()?.parse().ok()
    }

    fn thing(&mut self, deep: usize) -> Option<Thing> {
        self.skip();
        if deep > 40 {
            return Option::None;
        }
        Some(match self.peek()? {
            b'/' => {
                self.at += 1;
                let word = self.word();
                let (mut name, mut i) = (String::new(), 0);
                while i < word.len() {
                    // "#20" is a blank.
                    let hex = word.get(i + 1..i + 3).filter(|_| word[i] == b'#');
                    let hex = hex.and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
                    name.push(hex.unwrap_or(word[i]) as char);
                    i += if hex.is_some() { 3 } else { 1 };
                }
                Name(name)
            }
            b'(' => Text(self.text()),
            b'[' => {
                self.at += 1;
                let mut all = vec![];
                while !self.eat(b"]") {
                    all.push(self.thing(deep + 1)?);
                }
                List(all)
            }
            b'<' if self.d.get(self.at + 1) == Some(&b'<') => {
                self.at += 2;
                let mut all = vec![];
                while !self.eat(b">>") {
                    let Name(name) = self.thing(deep + 1)? else { return Option::None };
                    all.push((name, self.thing(deep + 1)?));
                }
                Dict(all)
            }
            b'<' => {
                self.at += 1;
                let mut digits = vec![];
                while let Some(b) = self.peek().filter(|b| *b != b'>') {
                    digits.extend((b as char).to_digit(16).map(|n| n as u8));
                    self.at += 1;
                }
                self.at += 1;
                Text(digits.chunks(2).map(|p| p[0] << 4 | p.get(1).unwrap_or(&0)).collect())
            }
            b'0'..=b'9' | b'+' | b'-' | b'.' => {
                let n: f64 = std::str::from_utf8(self.word()).ok()?.parse().unwrap_or(0.0);
                // "12 0 R" is one thing.
                let back = self.at;
                if n >= 0.0 && n.fract() == 0.0 && self.whole().is_some() && self.eat(b"R") {
                    return Some(Ref(n as u32));
                }
                self.at = back;
                Number(n)
            }
            _ => {
                if self.word().is_empty() {
                    return Option::None;
                }
                None
            }
        })
    }

    fn text(&mut self) -> Vec<u8> {
        let (mut out, mut deep) = (vec![], 0);
        while let Some(b) = self.peek() {
            self.at += 1;
            match b {
                b'(' => {
                    deep += 1;
                    if deep == 1 {
                        continue;
                    }
                }
                b')' => {
                    deep -= 1;
                    if deep == 0 {
                        break;
                    }
                }
                b'\\' => {
                    let Some(b) = self.peek() else { break };
                    self.at += 1;
                    match b {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' | b'f' | b'\n' => {}
                        b'\r' => self.at += (self.peek() == Some(b'\n')) as usize,
                        b'0'..=b'7' => {
                            let mut n = (b - b'0') as u32;
                            for _ in 0..2 {
                                let Some(d @ b'0'..=b'7') = self.peek() else { break };
                                n = n * 8 + (d - b'0') as u32;
                                self.at += 1;
                            }
                            out.push(n as u8);
                        }
                        b => out.push(b),
                    }
                    continue;
                }
                _ => {}
            }
            out.push(b);
        }
        out
    }
}

// ------------------------------------------------------------- the document

#[derive(Clone, Copy)]
enum Place {
    At(u64),
    /// In a packed stream of objects, with its place there.
    In(u32, usize),
}

struct Pdf<'a> {
    file: &'a File,
    places: HashMap<u32, Place>,
    trailer: Thing,
    /// The last stream of objects that was unpacked.
    last: RefCell<(u32, Vec<u8>)>,
}

/// Unpacked, no stream we look at is larger.
const MOST: usize = 32 << 20;

impl Pdf<'_> {
    fn open(file: &File) -> Result<Pdf<'_>> {
        let len = file.metadata()?.len();
        let from = len.saturating_sub(2048);
        let tail = part(file, from, 2048)?;
        let mark = tail.windows(9).rposition(|w| w == b"startxref").context("no PDF, or a damaged one")?;
        let mut at = Words { d: &tail, at: mark + 9 }.whole().context("damaged")?;
        let mut pdf = Pdf { file, places: HashMap::new(), trailer: None, last: RefCell::default() };
        let mut seen = vec![];
        while !seen.contains(&at) && seen.len() < 100 {
            seen.push(at);
            let trailer = pdf.places(at)?;
            if pdf.trailer == None {
                pdf.trailer = trailer.clone();
            }
            if let Some(more) = trailer.get("XRefStm").number() {
                pdf.places(more)?;
            }
            match trailer.get("Prev").number() {
                Some(n) => at = n,
                Option::None => break,
            }
        }
        Ok(pdf)
    }

    /// Reads one list of where objects are, and gives its trailer.
    fn places(&mut self, at: u64) -> Result<Thing> {
        let d = part(self.file, at, 16 << 20)?;
        let mut w = Words { d: &d, at: 0 };
        if !w.eat(b"xref") {
            let (dict, data) = self.stream_at(at)?;
            let widths: Vec<usize> =
                dict.get("W").list().iter().map(|n| n.number().unwrap_or(0).min(8) as usize).collect();
            let [a, b, c] = widths[..] else { bail!("damaged") };
            let size = [Number(0.0), dict.get("Size").clone()];
            let index = if dict.get("Index") == &None { &size[..] } else { dict.get("Index").list() };
            let mut rows = data.chunks_exact((a + b + c).max(1));
            for pair in index.as_chunks::<2>().0 {
                let (first, many) = (pair[0].number().unwrap_or(0), pair[1].number().unwrap_or(0));
                for n in 0..many.min(5_000_000) {
                    let Some(row) = rows.next() else { break };
                    let number = |from: usize, len: usize| {
                        row[from..from + len].iter().fold(0, |n, b| n << 8 | *b as u64)
                    };
                    let place = match if a == 0 { 1 } else { number(0, a) } {
                        1 => Place::At(number(a, b)),
                        2 => Place::In(number(a, b) as u32, number(a + b, c) as usize),
                        _ => continue,
                    };
                    self.places.entry((first + n) as u32).or_insert(place);
                }
            }
            return Ok(dict);
        }
        while !w.eat(b"trailer") {
            let (first, many) = (w.whole().context("damaged")?, w.whole().context("damaged")?);
            for n in 0..many {
                let at = w.whole().context("damaged")?;
                w.whole().context("damaged")?;
                w.skip();
                if w.word() == b"n" {
                    self.places.entry((first + n) as u32).or_insert(Place::At(at));
                }
            }
        }
        w.thing(0).context("damaged")
    }

    /// Follows references to the thing itself.
    fn see(&self, thing: &Thing) -> Thing {
        let mut thing = thing.clone();
        for _ in 0..10 {
            let Ref(n) = thing else { return thing };
            thing = self.object(n).unwrap_or(None);
        }
        None
    }

    fn object(&self, n: u32) -> Result<Thing> {
        match *self.places.get(&n).context("no such object")? {
            Place::At(at) => {
                // Most are small; a few are not.
                for len in [4 << 10, 1 << 20, 32 << 20] {
                    let d = part(self.file, at, len)?;
                    let mut w = Words { d: &d, at: 0 };
                    let head = w.whole().is_some() && w.whole().is_some() && w.eat(b"obj");
                    if let Some(thing) = w.thing(0).filter(|_| head && w.at < d.len()) {
                        return Ok(thing);
                    }
                }
                bail!("damaged")
            }
            Place::In(stream, i) => {
                let Some(Place::At(at)) = self.places.get(&stream) else { bail!("damaged") };
                let (dict, _) = self.head(*at)?;
                if self.last.borrow().0 != stream {
                    let data = self.stream_at(*at)?.1;
                    *self.last.borrow_mut() = (stream, data);
                }
                let last = self.last.borrow();
                let mut w = Words { d: &last.1, at: 0 };
                let mut place = 0;
                for _ in 0..=i {
                    w.whole().context("damaged")?;
                    place = w.whole().context("damaged")?;
                }
                let first = dict.get("First").number().context("damaged")?;
                w.at = (first + place) as usize;
                w.thing(0).context("damaged")
            }
        }
    }

    /// A stream's dictionary and where its data begins.
    fn head(&self, at: u64) -> Result<(Thing, u64)> {
        let d = part(self.file, at, 1 << 20)?;
        let mut w = Words { d: &d, at: 0 };
        if w.whole().is_none() || w.whole().is_none() || !w.eat(b"obj") {
            bail!("damaged");
        }
        let dict = w.thing(0).context("damaged")?;
        if !w.eat(b"stream") {
            bail!("no stream");
        }
        w.at += (w.peek() == Some(b'\r')) as usize;
        w.at += (w.peek() == Some(b'\n')) as usize;
        Ok((dict, at + w.at as u64))
    }

    fn stream_at(&self, at: u64) -> Result<(Thing, Vec<u8>)> {
        let (dict, from) = self.head(at)?;
        let len = self.see(dict.get("Length")).number().context("damaged")?;
        let mut data = part(self.file, from, len.min(MOST as u64))?;
        let filters = self.see(dict.get("Filter"));
        let hints = self.see(dict.get("DecodeParms"));
        for (i, f) in filters.list().iter().take(4).enumerate() {
            if f.is("FlateDecode") {
                data = match inflate::decompress_to_vec_zlib_with_limit(&data, MOST) {
                    Ok(all) => all,
                    // Many end a little early.
                    Err(e) => e.output,
                };
                let hint = self.see(hints.list().get(i).unwrap_or(&None));
                if hint.get("Predictor").number().unwrap_or(1) >= 10 {
                    let part = |name: &str, or: u64| {
                        hint.get(name).number().unwrap_or(or).clamp(1, 1 << 16) as usize
                    };
                    let bits = part("Colors", 1) * part("BitsPerComponent", 8);
                    let width = (part("Columns", 1) * bits).div_ceil(8);
                    if width > data.len() {
                        bail!("damaged");
                    }
                    data = lines(&data, width, bits.div_ceil(8));
                }
            }
        }
        Ok((dict, data))
    }

    fn stream(&self, thing: &Thing) -> Option<(Thing, Vec<u8>)> {
        let Ref(n) = thing else { return Option::None };
        let Some(Place::At(at)) = self.places.get(n) else { return Option::None };
        self.stream_at(*at).ok()
    }

    /// The picture that is the whole first page.
    fn cover(&self) -> Option<Vec<u8>> {
        let mut page = self.see(self.see(self.trailer.get("Root")).get("Pages"));
        let (mut inside, mut frame) = (None, None);
        for _ in 0..30 {
            for (name, kept) in [("Resources", &mut inside), ("MediaBox", &mut frame)] {
                let own = self.see(page.get(name));
                if own != None {
                    *kept = own;
                }
            }
            match self.see(page.get("Kids")).list().first() {
                Some(kid) if kid != &None => page = self.see(kid),
                _ => break,
            }
        }
        let side = |i: usize| match self.see(frame.list().get(i)?) {
            Number(n) => Some(n),
            _ => Option::None,
        };
        let shape = (side(2)? - side(0)?) / (side(3)? - side(1)?);
        let Dict(all) = self.see(inside.get("XObject")) else { return Option::None };
        for (_, thing) in all.iter().take(20) {
            let head = self.see(thing);
            let filters = self.see(head.get("Filter"));
            let size = |name: &str| self.see(head.get(name)).number().unwrap_or(0) as f64;
            let (w, h) = (size("Width"), size("Height"));
            let fills = w >= 200.0 && h >= 200.0 && (w / h / shape - 1.0).abs() < 0.12;
            if head.get("Subtype").is("Image")
                && fills
                && filters.list().last().is_some_and(|f| f.is("DCTDecode"))
            {
                return self.stream(thing).map(|s| s.1);
            }
        }
        Option::None
    }
}

/// Undoes the filter that keeps only what differs from the line above.
fn lines(d: &[u8], width: usize, step: usize) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::with_capacity(d.len());
    let mut above = vec![0; width];
    for row in d.chunks(width + 1) {
        let (kind, row) = (row[0], &row[1..]);
        let mut line = vec![0u8; width];
        for (i, b) in row.iter().enumerate() {
            let left = if i >= step { line[i - step] } else { 0 };
            let (up, corner) = (above[i], if i >= step { above[i - step] } else { 0 });
            let guess = match kind {
                1 => left,
                2 => up,
                3 => ((left as u16 + up as u16) / 2) as u8,
                4 => {
                    let p = left as i16 + up as i16 - corner as i16;
                    let far = |x: u8| (p - x as i16).abs();
                    match (far(left), far(up), far(corner)) {
                        (a, b, c) if a <= b && a <= c => left,
                        (_, b, c) if b <= c => up,
                        _ => corner,
                    }
                }
                _ => 0,
            };
            line[i] = b.wrapping_add(guess);
        }
        out.extend(&line);
        above = line;
    }
    out
}

pub fn read(file: &File) -> Result<Found> {
    let pdf = Pdf::open(file)?;
    let mut c = Change::default();
    // Newer files have an XML text about themselves.
    let root = pdf.see(pdf.trailer.get("Root"));
    if let Some((_, xml)) = pdf.stream(root.get("Metadata")) {
        let xml = text::decode(&xml, Some("utf-8"));
        let d = dom::parse_xml(&xml);
        let all = |name: &str| -> Vec<String> {
            let Some(top) = d.find(0, name) else { return vec![] };
            let items: Vec<u32> = d.descendants(top).filter(|i| d.name(*i) == "li").collect();
            items.iter().filter_map(|i| some(&d.text(*i))).collect()
        };
        c.title = all("title").into_iter().next();
        c.authors = writers(all("creator").iter().flat_map(|a| people(a)).collect());
        c.comment = all("description").first().map(|t| description(t)).filter(|t| !t.is_empty());
        c.publisher = some(&all("publisher").join(", "));
        c.languages = codes(&all("language").iter().map(String::as_str).collect::<Vec<_>>());
        c.tags = Some(parts(&all("subject").join(","), ',')).filter(|t| !t.is_empty());
    }
    // Locked files keep the rest to themselves.
    if pdf.trailer.get("Encrypt") == &None {
        let info = pdf.see(pdf.trailer.get("Info"));
        let words = |name: &str| match pdf.see(info.get(name)) {
            Text(t) => some(&text::decode(&t, Option::None)),
            _ => Option::None,
        };
        c.title = c.title.or_else(|| words("Title"));
        c.authors = c.authors.or_else(|| writers(people(&words("Author")?)));
        c.comment = c.comment.or_else(|| words("Subject").map(|t| description(&t)));
        c.tags = c.tags.or_else(|| words("Keywords").map(|t| parts(&t, ',')));
        return Ok(Found { change: c, cover: pdf.cover() });
    }
    Ok(Found { change: c, cover: Option::None })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn things() {
        let see = |t: &str| Words { d: t.as_bytes(), at: 0 }.thing(0);
        assert_eq!(see(" % c\n <</A#42 [1 2 0 R -.5] /T(a\\(b\\051(c)\\101)>> "), {
            let list = List(vec![Number(1.0), Ref(2), Number(-0.5)]);
            Some(Dict(vec![("AB".into(), list), ("T".into(), Text(b"a(b)(c)A".to_vec()))]))
        });
        assert_eq!((see("<48 6>"), see("true")), (Some(Text(b"H`".to_vec())), Some(None)));
        for odd in ["", "<<", "[1", "[<48", "<</A", "(a", ")", "<<1 2>>", &"[".repeat(500)] {
            assert!(!matches!(see(odd), Some(Dict(_) | List(_))), "{odd}");
        }
        assert_eq!(lines(&[2, 1, 2, 2, 1, 1, 1, 5, 1], 2, 1), [1, 2, 2, 3, 5, 6]);
    }

    #[test]
    fn a_row_that_is_wider_than_the_file() {
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(b"\x02abc", 6);
        for (hint, fine) in
            [("/Columns 3", true), ("/Columns 60000 /Colors 60000 /BitsPerComponent 60000", false)]
        {
            let head = format!("1 0 obj <</Length {} /Filter /FlateDecode", packed.len());
            let mut d = format!("{head} /DecodeParms <</Predictor 12 {hint}>>>> stream\n").into_bytes();
            d.extend(&packed);
            let path = std::env::temp_dir().join(format!("brenreader-{}.pdf", crate::util::token(8)));
            std::fs::write(&path, d).unwrap();
            let file = File::open(&path).unwrap();
            std::fs::remove_file(&path).unwrap();
            let pdf = Pdf { file: &file, places: HashMap::new(), trailer: None, last: RefCell::default() };
            let found = pdf.stream_at(0).map(|s| s.1).unwrap_or_default();
            assert_eq!(found, if fine { &b"abc"[..] } else { b"" });
        }
    }
}
