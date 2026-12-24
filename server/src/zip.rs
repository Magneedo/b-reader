//! ZIP archives (EPUB): the directory once, then single entries; and writing
//! one, with untouched entries copied as they are packed.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;

use anyhow::{Context, Result, bail};
use miniz_oxide::{deflate, inflate};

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
        let entries = Zip::directory(&file).context("not a readable zip archive")?;
        // The last entry of a name counts, as in other readers.
        let index = entries.iter().enumerate().map(|(i, e)| (e.name.clone(), i)).collect();
        Ok(Zip { file, entries, index })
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
        if size > 64 << 20 || count > 100_000 {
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
        (entries.len() as u64 == count).then_some(entries)
    }

    pub fn find(&self, name: &str) -> Option<usize> {
        self.index.get(name).copied()
    }

    pub fn read(&self, name: &str) -> Result<Vec<u8>> {
        self.entry(self.find(name).with_context(|| format!("{name} is not in the archive"))?)
    }

    pub fn entry(&self, i: usize) -> Result<Vec<u8>> {
        let e = &self.entries[i];
        if e.size > 256 << 20 {
            bail!("{} is too large", e.name);
        }
        let data = self.packed(e)?;
        let out = match e.method {
            0 => Some(data),
            8 => inflate::decompress_to_vec_with_limit(&data, e.size as usize).ok(),
            _ => bail!("the archive uses an unknown compression"),
        };
        let whole = |o: &Vec<u8>| o.len() as u64 == e.size && crc32(o) == e.crc;
        out.filter(whole).with_context(|| format!("{} is damaged", e.name))
    }

    fn packed(&self, e: &Entry) -> Result<Vec<u8>> {
        if e.packed > 256 << 20 || e.locked {
            bail!("cannot read {}", e.name);
        }
        let mut head = [0; 30];
        self.file.read_exact_at(&mut head, e.at)?;
        if !head.starts_with(b"PK\x03\x04") {
            bail!("the archive is damaged");
        }
        let skip = 30 + int(&head, 26, 2).unwrap_or(0) + int(&head, 28, 2).unwrap_or(0);
        let mut data = vec![0; e.packed as usize];
        self.file.read_exact_at(&mut data, e.at + skip)?;
        Ok(data)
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
            true => self.put(name, &deflate::compress_to_vec(data, 6), size, crc, 8),
            false => self.put(name, data, size, crc, 0),
        }
    }

    /// Copies an entry without unpacking it.
    pub fn copy(&mut self, zip: &Zip, i: usize) -> Result<()> {
        let e = &zip.entries[i];
        Ok(self.put(&e.name, &zip.packed(e)?, e.size, e.crc, e.method)?)
    }

    fn put(&mut self, name: &str, data: &[u8], size: u64, crc: u32, method: u16) -> io::Result<()> {
        if self.at + data.len() as u64 > u32::MAX as u64 || size > u32::MAX as u64 {
            return Err(io::Error::other("the archive would be too large"));
        }
        // Names are UTF-8 (bit 11); the date is 1 January 1980.
        let mut common = vec![20, 0, 0, 8];
        common.extend(method.to_le_bytes());
        common.extend([0, 0, 0x21, 0]);
        common.extend(crc.to_le_bytes());
        common.extend((data.len() as u32).to_le_bytes());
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
        self.to.write_all(data)?;
        self.at += (head.len() + data.len()) as u64;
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
    }
}
