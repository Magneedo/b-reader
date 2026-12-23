//! MOBI and AZW3: the text and pictures inside a Palm database.

use std::collections::HashMap;

use anyhow::{Context, Result, bail};

#[derive(Default)]
pub struct Mobi {
    pub title: String,
    pub author: String,
    pub description: String,
    pub text: Vec<u8>,
    /// Text is UTF-8, or else Windows-1252.
    pub utf8: bool,
    /// Pictures by their number, counted from 1.
    pub images: HashMap<String, Vec<u8>>,
}

fn int(b: &[u8], at: usize, len: usize) -> Option<usize> {
    let bytes = b.get(at..at + len)?;
    Some(bytes.iter().fold(0, |n, b| n << 8 | *b as usize))
}

pub fn read(file: &[u8]) -> Result<Mobi> {
    if !matches!(file.get(60..68), Some(b"BOOKMOBI" | b"TEXtREAd")) {
        bail!("not a readable MOBI file");
    }
    parse(file).context("not a readable MOBI file")?
}

/// None for a file that ends early or points outside itself.
fn parse(file: &[u8]) -> Option<Result<Mobi>> {
    let count = int(file, 76, 2)?;
    let start = |i: usize| match i == count {
        true => Some(file.len()),
        false => int(file, 78 + i * 8, 4),
    };
    let record = |i: usize| {
        (i < count)
            .then(|| file.get(start(i)?..start(i + 1)?))
            .flatten()
    };
    let head = record(0)?;
    let (compression, records) = (int(head, 0, 2)?, int(head, 8, 2)?);
    if int(head, 12, 2)? != 0 {
        return Some(Err(anyhow::anyhow!("this book is DRM-protected")));
    }
    let has_header = head.get(16..20) == Some(b"MOBI");
    let header = |at: usize, len: usize| has_header.then(|| int(head, at, len)).flatten();
    let length = header(20, 4).unwrap_or(0);
    let mut book = Mobi {
        utf8: header(28, 4) == Some(65001),
        ..Default::default()
    };
    let text = |b: &[u8]| match std::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        Err(_) => crate::book::windows_1252(b),
    };
    if let (Some(at), Some(len)) = (header(84, 4), header(88, 4)) {
        book.title = head.get(at..at + len).map(text).unwrap_or_default();
    }
    if header(128, 4).is_some_and(|flags| flags & 0x40 != 0) {
        let exth = 16 + length;
        let mut at = exth + 12;
        for _ in 0..int(head, exth + 8, 4).unwrap_or(0).min(1000) {
            let (Some(kind), Some(size)) = (int(head, at, 4), int(head, at + 4, 4)) else {
                break;
            };
            let value = head.get(at + 8..at + size.max(8)).map(text);
            match (kind, value) {
                (100, Some(v)) if book.author.is_empty() => book.author = v,
                (100, Some(v)) => book.author = format!("{}, {v}", book.author),
                (103, Some(v)) => book.description = v,
                (503, Some(v)) => book.title = v,
                _ => {}
            }
            at += size.max(8);
        }
    }

    // Bytes after the text of each record, by the header's flags.
    let flags = match length >= 228 {
        true => header(242, 2).unwrap_or(0),
        false => 0,
    };
    let trimmed = |mut r: &'_ [u8]| -> usize {
        let whole = r;
        for _ in 0..(flags >> 1).count_ones() {
            let mut size = 0;
            for b in &r[r.len().saturating_sub(4)..] {
                if b & 0x80 != 0 {
                    size = 0;
                }
                size = size << 7 | (*b & 0x7f) as usize;
            }
            r = &r[..r.len().saturating_sub(size)];
        }
        if flags & 1 != 0 {
            let extra = r.last().map_or(0, |b| (*b & 3) as usize + 1);
            r = &r[..r.len().saturating_sub(extra)];
        }
        whole.len().min(r.len())
    };
    let huffman = match compression {
        17480 => {
            let (first, n) = (header(112, 4)?, header(116, 4)?);
            let dictionaries = (1..n).map_while(|i| record(first + i)).collect();
            Some(Huffman::new(record(first)?, dictionaries)?)
        }
        1 | 2 => None,
        _ => return None,
    };
    for i in 1..=records {
        let r = record(i)?;
        let r = &r[..trimmed(r)];
        match (&huffman, compression) {
            (Some(h), _) => h.unpack(r, &mut book.text, 0)?,
            (None, 2) => palmdoc(r, &mut book.text)?,
            _ => book.text.extend_from_slice(r),
        }
        if book.text.len() > 256 << 20 {
            return None;
        }
    }

    let is_image = |b: &[u8]| {
        [&b"\xff\xd8"[..], b"\x89PNG", b"GIF8", b"BM"]
            .iter()
            .any(|m| b.starts_with(m))
    };
    if let Some(first) = header(108, 4).filter(|f| *f < count) {
        for i in first..count {
            if let Some(image) = record(i).filter(|r| is_image(r)) {
                book.images
                    .insert((i - first + 1).to_string(), image.to_vec());
            }
        }
    }
    Some(Ok(book))
}

fn palmdoc(r: &[u8], out: &mut Vec<u8>) -> Option<()> {
    let mut i = 0;
    while let Some(&b) = r.get(i) {
        i += 1;
        match b {
            1..=8 => {
                out.extend_from_slice(r.get(i..i + b as usize)?);
                i += b as usize;
            }
            0 | 9..=0x7f => out.push(b),
            0x80..=0xbf => {
                let Some(&next) = r.get(i) else { break };
                i += 1;
                let pair = (b as usize) << 8 | next as usize;
                let (back, len) = (pair >> 3 & 0x7ff, (pair & 7) + 3);
                let from = out.len().checked_sub(back).filter(|_| back > 0)?;
                (from..from + len).for_each(|k| out.push(out[k]));
            }
            _ => out.extend([b' ', b ^ 0x80]),
        }
    }
    Some(())
}

struct Huffman<'a> {
    /// By the next 8 bits: code length, whether it ends there, highest code.
    short: Vec<(u32, bool, u32)>,
    /// By code length: lowest and highest code.
    long: [(u32, u32); 33],
    phrases: Vec<(&'a [u8], bool)>,
}

impl<'a> Huffman<'a> {
    fn new(huff: &[u8], dictionaries: Vec<&'a [u8]>) -> Option<Self> {
        if !huff.starts_with(b"HUFF") {
            return None;
        }
        let (cache, base) = (int(huff, 8, 4)?, int(huff, 12, 4)?);
        let widen = |code: usize, len: u32| {
            (((code as u64 + 1) << (32 - len.min(32))).wrapping_sub(1)) as u32
        };
        let short = (0..256)
            .map(|i| {
                let v = int(huff, cache + i * 4, 4)?;
                let len = v as u32 & 0x1f;
                (len > 0).then(|| (len, v & 0x80 != 0, widen(v >> 8, len)))
            })
            .collect::<Option<Vec<_>>>()?;
        let mut long = [(0, 0); 33];
        for (i, codes) in long.iter_mut().enumerate().skip(1) {
            let (low, high) = (
                int(huff, base + (i - 1) * 8, 4)?,
                int(huff, base + (i - 1) * 8 + 4, 4)?,
            );
            let low = ((low as u64) << (32 - i)) as u32;
            *codes = (low, widen(high, i as u32));
        }
        let mut phrases = vec![];
        for d in dictionaries {
            let (total, bits) = (int(d, 8, 4)?, int(d, 12, 4)?.min(16));
            for i in 0..(1usize << bits).min(total.saturating_sub(phrases.len())) {
                let at = 16 + int(d, 16 + i * 2, 2)?;
                let len = int(d, at, 2)?;
                phrases.push((d.get(at + 2..at + 2 + (len & 0x7fff))?, len & 0x8000 != 0));
            }
        }
        Some(Huffman {
            short,
            long,
            phrases,
        })
    }

    fn unpack(&self, data: &[u8], out: &mut Vec<u8>, depth: usize) -> Option<()> {
        if depth > 32 || out.len() > 256 << 20 {
            return None;
        }
        let total = data.len() * 8;
        let mut at = 0;
        while at < total {
            let window = (0..5).fold(0u64, |n, i| {
                n << 8 | data.get(at / 8 + i).copied().unwrap_or(0) as u64
            });
            let code = (window >> (8 - at % 8)) as u32;
            let (mut len, ends, mut high) = self.short[(code >> 24) as usize];
            if !ends {
                while len < 32 && code < self.long[len as usize].0 {
                    len += 1;
                }
                high = self.long[len as usize].1;
            }
            at += len as usize;
            if at > total {
                break;
            }
            let index = high.wrapping_sub(code).checked_shr(32 - len).unwrap_or(0);
            let (phrase, plain) = *self.phrases.get(index as usize)?;
            match plain {
                true => out.extend_from_slice(phrase),
                false => self.unpack(phrase, out, depth + 1)?,
            }
        }
        Some(())
    }
}
