//! ZIP archives (EPUB): the directory once, then single entries; and writing
//! one, with untouched entries copied as they are packed.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Error, Result};
use miniz_oxide::{deflate, inflate};

use crate::http::Status;
use crate::text;

/// What an entry and a text may take unpacked: a small archive can hold a lot
/// of nothing.
const MOST: u64 = 24 << 20;
const MOST_TEXT: u64 = 8 << 20;
/// Large texts wait for each other, so that few of them are in memory at once.
const LARGE: u64 = 1 << 20;
static TURN: Mutex<()> = Mutex::new(());

/// The archive is at fault, not this program.
pub fn damaged(why: impl Into<String>) -> Error {
    Error::new(Status(422)).context(why.into())
}

pub struct Entry {
    pub name: String,
    pub size: u64,
    packed: u64,
    at: u64,
    crc: u32,
    method: u16,
    locked: bool,
}

pub struct Zip {
    file: File,
    pub entries: Vec<Entry>,
    index: HashMap<String, usize>,
    turn: OnceCell<MutexGuard<'static, ()>>,
}

fn int(b: &[u8], at: usize, len: usize) -> Option<u64> {
    let bytes = b.get(at..at + len)?;
    Some(bytes.iter().rev().fold(0, |n, b| n << 8 | *b as u64))
}

pub fn crc32(data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 == 1 { c >> 1 ^ 0xedb8_8320 } else { c >> 1 };
                k += 1;
            }
            table[i] = c;
            i += 1;
        }
        table
    };
    !data.iter().fold(!0, |c, b| c >> 8 ^ TABLE[(c as u8 ^ b) as usize])
}

impl Zip {
    pub fn open(path: &Path) -> Result<Zip> {
        Zip::of(File::open(path)?)
    }

    pub fn of(file: File) -> Result<Zip> {
        let entries = Zip::directory(&file).ok_or_else(|| damaged("not a readable zip archive"))?;
        // The last entry of a name counts, as in other readers.
        let index = entries.iter().enumerate().map(|(i, e)| (e.name.clone(), i)).collect();
        Ok(Zip { file, entries, index, turn: OnceCell::new() })
    }

    fn directory(file: &File) -> Option<Vec<Entry>> {
        let len = file.metadata().ok()?.len();
        let read = |at: u64, n: u64| {
            let mut b = vec![0; n as usize];
            file.read_exact_at(&mut b, at).ok().map(|_| b)
        };
        let from = len.saturating_sub(65_557);
        let tail = read(from, len - from)?;
        let end = tail.windows(4).rposition(|w| w == b"PK\x05\x06")?;
        let (mut count, mut size, mut at) =
            (int(&tail, end + 10, 2)?, int(&tail, end + 12, 4)?, int(&tail, end + 16, 4)?);
        let mut start = from + end as u64;
        if (count == 0xffff || at == 0xffff_ffff)
            && let Some(locator) = end.checked_sub(20)
            && tail[locator..].starts_with(b"PK\x06\x07")
        {
            start = int(&tail, locator + 8, 8)?;
            let wide = read(start, 56).filter(|w| w.starts_with(b"PK\x06\x06"))?;
            (count, size, at) = (int(&wide, 32, 8)?, int(&wide, 40, 8)?, int(&wide, 48, 8)?);
        }
        // Bytes put in front of an archive shift every address in it.
        let shift = start.checked_sub(size)?.checked_sub(at)?;
        if size > 16 << 20 || count > 100_000 {
            return None;
        }
        let d = read(at + shift, size)?;
        let mut entries = Vec::with_capacity(count.min(20_000) as usize);
        let mut p = 0;
        while entries.len() < count as usize && d.get(p..p + 4) == Some(b"PK\x01\x02") {
            let length = |at: usize| int(&d, p + at, 2).map(|n| n as usize);
            let (name, extra, note) = (length(28)?, length(30)?, length(32)?);
            let mut e = Entry {
                name: String::from_utf8_lossy(d.get(p + 46..p + 46 + name)?).into_owned(),
                locked: int(&d, p + 8, 2)? & 1 != 0,
                method: int(&d, p + 10, 2)? as u16,
                crc: int(&d, p + 16, 4)? as u32,
                packed: int(&d, p + 20, 4)?,
                size: int(&d, p + 24, 4)?,
                at: int(&d, p + 42, 4)?,
            };
            let mut x = p + 46 + name;
            let extra_end = x + extra;
            if extra_end + note > d.len() {
                return None;
            }
            while x + 4 <= extra_end {
                let (id, n) = (int(&d, x, 2)?, int(&d, x + 2, 2)? as usize);
                if id == 1 {
                    let mut wide = x + 4;
                    for field in [&mut e.size, &mut e.packed, &mut e.at] {
                        if *field == 0xffff_ffff {
                            *field = int(&d, wide, 8)?;
                            wide += 8;
                        }
                    }
                }
                x += 4 + n;
            }
            if e.method == 0 && !e.locked && e.packed != e.size {
                return None;
            }
            e.at = e.at.checked_add(shift)?;
            entries.push(e);
            p = extra_end + note;
        }
        // Entries that share their bytes would unpack to more than any disk has.
        let all: u64 = entries.iter().map(|e| e.packed).fold(0, u64::saturating_add);
        (entries.len() as u64 == count && all <= len).then_some(entries)
    }

    pub fn find(&self, name: &str) -> Option<usize> {
        self.index.get(name).copied()
    }

    pub fn read(&self, name: &str) -> Result<Vec<u8>> {
        self.entry(self.place(name)?)
    }

    fn place(&self, name: &str) -> Result<usize> {
        self.find(name).ok_or_else(|| damaged(format!("{name} is not in the archive")))
    }

    pub fn read_text(&self, name: &str) -> Result<String> {
        self.text(self.place(name)?)
    }

    /// A text to take apart, which takes much more memory than the text.
    pub fn text(&self, i: usize) -> Result<String> {
        let e = &self.entries[i];
        if e.size > MOST_TEXT {
            return Err(damaged(format!("{} is too large", e.name)));
        }
        if e.size > LARGE {
            self.turn.get_or_init(|| TURN.lock().unwrap_or_else(PoisonError::into_inner));
        }
        Ok(text::decode(&self.entry(i)?, None))
    }

    pub fn entry(&self, i: usize) -> Result<Vec<u8>> {
        let e = &self.entries[i];
        if e.size > MOST || e.packed > MOST {
            return Err(damaged(format!("{} is too large", e.name)));
        }
        let mut data = vec![0; e.packed as usize];
        self.file.read_exact_at(&mut data, self.start(e)?)?;
        let out = match e.method {
            0 => Some(data),
            8 => inflate::decompress_to_vec_with_limit(&data, e.size as usize).ok(),
            _ => None,
        };
        let whole = |o: &Vec<u8>| o.len() as u64 == e.size && crc32(o) == e.crc;
        out.filter(whole).ok_or_else(|| damaged(format!("{} is damaged", e.name)))
    }

    /// Where the packed bytes of an entry start.
    fn start(&self, e: &Entry) -> Result<u64> {
        let mut head = [0; 30];
        let read = self.file.read_exact_at(&mut head, e.at);
        if e.locked || read.is_err() || !head.starts_with(b"PK\x03\x04") {
            return Err(damaged(format!("cannot read {}", e.name)));
        }
        Ok(e.at + 30 + int(&head, 26, 2).unwrap_or(0) + int(&head, 28, 2).unwrap_or(0))
    }
}

/// Writes an archive front to back.
pub struct Writer<W: Write> {
    to: W,
    at: u64,
    directory: Vec<u8>,
    count: u16,
}

impl<W: Write> Writer<W> {
    pub fn new(to: W) -> Writer<W> {
        Writer { to, at: 0, directory: vec![], count: 0 }
    }

    /// Adds a file; `pack` compresses it.
    pub fn add(&mut self, name: &str, data: &[u8], pack: bool) -> io::Result<()> {
        let (crc, size) = (crc32(data), data.len() as u64);
        match pack {
            true => {
                let packed = deflate::compress_to_vec(data, 6);
                self.put(name, &packed[..], packed.len() as u64, size, crc, 8)
            }
            false => self.put(name, data, size, size, crc, 0),
        }
    }

    /// Copies an entry without unpacking it.
    pub fn copy(&mut self, zip: &Zip, i: usize) -> Result<()> {
        let e = &zip.entries[i];
        let mut from = &zip.file;
        from.seek(SeekFrom::Start(zip.start(e)?))?;
        Ok(self.put(&e.name, from, e.packed, e.size, e.crc, e.method)?)
    }

    /// `packed` bytes of `data` as an entry.
    fn put(
        &mut self,
        name: &str,
        data: impl Read,
        packed: u64,
        size: u64,
        crc: u32,
        method: u16,
    ) -> io::Result<()> {
        if self.at + packed > u32::MAX as u64 || size > u32::MAX as u64 {
            return Err(io::Error::other("the archive would be too large"));
        }
        // Names are UTF-8 (bit 11); the date is 1 January 1980.
        let mut common = vec![20, 0, 0, 8];
        common.extend(method.to_le_bytes());
        common.extend([0, 0, 0x21, 0]);
        common.extend(crc.to_le_bytes());
        common.extend((packed as u32).to_le_bytes());
        common.extend((size as u32).to_le_bytes());
        common.extend((name.len() as u16).to_le_bytes());
        common.extend([0, 0]);
        self.directory.extend(b"PK\x01\x02\x14\x00");
        self.directory.extend(&common);
        self.directory.extend([0; 10]);
        self.directory.extend((self.at as u32).to_le_bytes());
        self.directory.extend(name.bytes());
        self.count = self.count.checked_add(1).ok_or(io::Error::other("the archive has too many files"))?;
        let head = [b"PK\x03\x04", &common[..], name.as_bytes()].concat();
        self.to.write_all(&head)?;
        if io::copy(&mut data.take(packed), &mut self.to)? != packed {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.at += head.len() as u64 + packed;
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<W> {
        let mut end = std::mem::take(&mut self.directory);
        let size = end.len() as u32;
        end.extend(b"PK\x05\x06\0\0\0\0");
        end.extend(self.count.to_le_bytes());
        end.extend(self.count.to_le_bytes());
        end.extend(size.to_le_bytes());
        end.extend((self.at as u32).to_le_bytes());
        end.extend([0, 0]);
        self.to.write_all(&end)?;
        Ok(self.to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archives() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        let dir = std::env::temp_dir();
        let mut w = Writer::new(crate::http::temporary(&dir).unwrap());
        w.add("mimetype", b"application/epub+zip", false).unwrap();
        w.add("a/ü.txt", &[b'x'; 5000], true).unwrap();
        let first = Zip::of(w.finish().unwrap()).unwrap();
        let mut w = Writer::new(crate::http::temporary(&dir).unwrap());
        w.copy(&first, 1).unwrap();
        w.add("new", b"", true).unwrap();
        let second = Zip::of(w.finish().unwrap()).unwrap();
        assert_eq!(first.read("mimetype").unwrap(), b"application/epub+zip");
        assert_eq!(second.read("a/ü.txt").unwrap(), [b'x'; 5000]);
        assert_eq!(second.read("new").unwrap(), b"");
        assert!(second.read("mimetype").is_err());
        assert_eq!(second.read_text("a/ü.txt").unwrap(), "x".repeat(5000));

        // A small archive with a large text.
        let mut w = Writer::new(crate::http::temporary(&dir).unwrap());
        w.add("page", &vec![b' '; MOST_TEXT as usize + 1], true).unwrap();
        let bomb = Zip::of(w.finish().unwrap()).unwrap();
        let why = bomb.read_text("page").unwrap_err();
        assert_eq!(why.downcast_ref::<Status>().map(|s| s.0), Some(422));
    }
}
