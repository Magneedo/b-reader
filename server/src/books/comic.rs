//! Comics: archives (ZIP or TAR) of pictures in the order of their names.

use std::cmp::Ordering;
use std::fs::File;
use std::os::unix::fs::FileExt;

use anyhow::{Context, Result};

use crate::zip::{Zip, damaged};

pub enum Archive {
    Zip(Zip),
    /// Names, places and sizes.
    Tar(File, Vec<(String, u64, u64)>),
}

pub struct Comic {
    archive: Archive,
    /// The pictures as places in the archive.
    pub pages: Vec<usize>,
}

/// Pictures browsers show.
const PICTURES: [(&str, &str); 8] = [
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("png", "image/png"),
    ("webp", "image/webp"),
    ("gif", "image/gif"),
    ("avif", "image/avif"),
    ("bmp", "image/bmp"),
    ("jxl", "image/jxl"),
];

pub fn picture(name: &str) -> Option<&'static str> {
    let ending = name.rsplit_once('.')?.1;
    PICTURES.iter().find(|p| p.0.eq_ignore_ascii_case(ending)).map(|p| p.1)
}

impl Archive {
    pub fn open(file: File) -> Result<Archive> {
        let mut start = [0; 2];
        let _ = file.read_at(&mut start, 0);
        if &start == b"PK" {
            return Ok(Archive::Zip(Zip::of(file)?));
        }
        let entries = tar(&file).ok_or_else(|| damaged("not a readable comic"))?;
        Ok(Archive::Tar(file, entries))
    }

    pub fn names(&self) -> Vec<&str> {
        match self {
            Archive::Zip(z) => z.entries.iter().map(|e| e.name.as_str()).collect(),
            Archive::Tar(_, all) => all.iter().map(|e| e.0.as_str()).collect(),
        }
    }

    pub fn read(&self, i: usize) -> Result<Vec<u8>> {
        match self {
            Archive::Zip(z) => z.entry(i),
            Archive::Tar(file, all) => {
                let (name, at, size) = all.get(i).context("no such file")?;
                if *size > 24 << 20 {
                    return Err(damaged(format!("{name} is too large")));
                }
                let mut data = vec![0; *size as usize];
                file.read_exact_at(&mut data, *at)?;
                Ok(data)
            }
        }
    }
}

impl Comic {
    pub fn open(file: File) -> Result<Comic> {
        let archive = Archive::open(file)?;
        let names = archive.names();
        let hidden =
            |n: &str| n.starts_with("__MACOSX/") || n.rsplit('/').next().unwrap_or(n).starts_with('.');
        let mut pages: Vec<usize> =
            (0..names.len()).filter(|i| picture(names[*i]).is_some() && !hidden(names[*i])).collect();
        pages.sort_by(|a, b| natural(names[*a], names[*b]));
        Ok(Comic { archive, pages })
    }

    /// A page with its type.
    pub fn page(&self, n: usize) -> Result<Option<(Vec<u8>, &'static str)>> {
        let Some(i) = self.pages.get(n) else { return Ok(None) };
        let mime = picture(self.archive.names()[*i]).unwrap_or("application/octet-stream");
        Ok(Some((self.archive.read(*i)?, mime)))
    }

    /// A file by its name, wherever it lies.
    pub fn file(&self, name: &str) -> Option<Vec<u8>> {
        let same = |n: &&str| n.rsplit('/').next().is_some_and(|n| n.eq_ignore_ascii_case(name));
        self.archive.read(self.archive.names().iter().position(same)?).ok()
    }
}

/// "page 9" before "page 10".
pub fn natural(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.as_bytes(), b.as_bytes());
    loop {
        let number = |s: &[u8]| s.iter().take_while(|c| c.is_ascii_digit()).count();
        let (n, m) = (number(x), number(y));
        if n > 0 && m > 0 {
            fn bare(s: &[u8]) -> &[u8] {
                &s[s.iter().take_while(|c| **c == b'0').count()..]
            }
            let (p, q) = (bare(&x[..n]), bare(&y[..m]));
            let order = p.len().cmp(&q.len()).then_with(|| p.cmp(q));
            if order.is_ne() {
                return order;
            }
            (x, y) = (&x[n..], &y[m..]);
            continue;
        }
        match (x, y) {
            ([], []) => return a.cmp(b),
            ([], _) => return Ordering::Less,
            (_, []) => return Ordering::Greater,
            ([c, rest @ ..], [d, more @ ..]) => {
                let order = c.to_ascii_lowercase().cmp(&d.to_ascii_lowercase());
                if order.is_ne() {
                    return order;
                }
                (x, y) = (rest, more);
            }
        }
    }
}

/// The files in a TAR.
fn tar(file: &File) -> Option<Vec<(String, u64, u64)>> {
    let end = file.metadata().ok()?.len();
    let text = |b: &[u8]| String::from_utf8_lossy(b.split(|c| *c == 0).next().unwrap_or(b"")).into_owned();
    let (mut at, mut all, mut long) = (0, vec![], None::<String>);
    while at + 512 <= end && all.len() < 100_000 {
        let mut head = [0; 512];
        file.read_exact_at(&mut head, at).ok()?;
        if head[..100].iter().all(|b| *b == 0) {
            break;
        }
        // The sum of the header, with blanks in its own place, tells a TAR from
        // anything else.
        let octal = |b: &[u8]| u64::from_str_radix(text(b).trim(), 8).ok();
        let sum: u64 =
            head.iter().enumerate().map(|(i, b)| if (148..156).contains(&i) { 32 } else { *b as u64 }).sum();
        if octal(&head[148..156])? != sum {
            return None;
        }
        // Sizes past 8 GB are written differently; no comic has one.
        let size = octal(&head[124..136])?;
        let start = at + 512;
        at = start.checked_add(size.checked_next_multiple_of(512)?)?;
        let part = |most: u64| {
            let mut data = vec![0; size.min(most) as usize];
            file.read_exact_at(&mut data, start).ok().map(|_| data)
        };
        match head[156] {
            // The next entry's name, when it is long: GNU's way and the later one.
            b'L' => long = Some(text(&part(64 << 10)?)),
            b'x' => {
                let notes = part(64 << 10)?;
                let notes = String::from_utf8_lossy(&notes).into_owned();
                long = notes.lines().find_map(|l| l.split_once(" path=")).map(|l| l.1.to_string()).or(long);
            }
            b'0' | 0 if start + size <= end => {
                let (name, front) = (text(&head[..100]), text(&head[345..500]));
                let ustar = &head[257..262] == b"ustar" && !front.is_empty();
                let name = if ustar { format!("{front}/{name}") } else { name };
                all.push((long.take().unwrap_or(name), start, size));
            }
            _ => long = None,
        }
    }
    Some(all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn order_of_pages() {
        let mut all = ["p10.jpg", "P2.jpg", "p1.jpg", "p01b.jpg", "a/2.png", "a/11.png", "", "p1"];
        all.sort_by(|a, b| natural(a, b));
        assert_eq!(all, ["", "a/2.png", "a/11.png", "p1", "p1.jpg", "p01b.jpg", "P2.jpg", "p10.jpg"]);
    }

    #[test]
    fn tapes() {
        let mut out = vec![];
        let long = format!("{}/é.png", "x".repeat(120));
        let files: [(&str, u8, &[u8]); 4] =
            [("2.jpg", b'0', b"two"), ("n", b'L', long.as_bytes()), ("cut", b'0', b""), ("d", b'5', b"")];
        for (name, kind, data) in files {
            let mut head = [0u8; 512];
            head[..name.len()].copy_from_slice(name.as_bytes());
            head[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
            head[156] = kind;
            head[148..156].fill(b' ');
            let sum: u64 = head.iter().map(|b| *b as u64).sum();
            head[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
            out.extend(head);
            out.extend(data);
            out.resize(out.len().next_multiple_of(512), 0);
        }
        out.extend([0; 1024]);
        let file = |data: &[u8]| {
            let mut f = crate::http::temporary(&std::env::temp_dir()).unwrap();
            f.write_all(data).unwrap();
            f
        };
        let comic = Comic::open(file(&out)).unwrap();
        assert_eq!(comic.archive.names(), ["2.jpg", &long]);
        assert_eq!(comic.page(0).unwrap().unwrap(), (b"two".to_vec(), "image/jpeg"));
        assert!(comic.page(9).unwrap().is_none() && comic.file("2.JPG").is_some());
        assert!(Comic::open(file(b"junk that is no archive")).unwrap().pages.is_empty());
        assert!(Comic::open(file(&[7; 2000])).is_err() && Comic::open(file(&out[..700])).is_ok());
    }
}
