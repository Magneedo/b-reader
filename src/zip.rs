//! Reading zip archives (EPUB, CBZ): the directory once, then single entries.
//! zlib comes with MuPDF.

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;

use anyhow::{Context, Result, bail};

#[repr(C)]
struct Stream {
    next_in: *const u8,
    avail_in: c_uint,
    total_in: c_ulong,
    next_out: *mut u8,
    avail_out: c_uint,
    total_out: c_ulong,
    message: *const c_char,
    state: *mut c_void,
    alloc: *const c_void,
    free: *const c_void,
    opaque: *mut c_void,
    data_type: c_int,
    adler: c_ulong,
    reserved: c_ulong,
}

unsafe extern "C" {
    fn inflateInit2_(s: *mut Stream, bits: c_int, version: *const c_char, size: c_int) -> c_int;
    fn inflate(s: *mut Stream, flush: c_int) -> c_int;
    fn inflateEnd(s: *mut Stream) -> c_int;
    fn crc32(crc: c_ulong, data: *const u8, len: c_uint) -> c_ulong;
}

/// Unpacks raw deflate data that must come to exactly `size` bytes.
pub fn unpack(data: &[u8], size: usize) -> Option<Vec<u8>> {
    let mut out: Vec<u8> = Vec::with_capacity(size);
    let mut s: Stream = unsafe { std::mem::zeroed() };
    let made = unsafe { inflateInit2_(&mut s, -15, c"1".as_ptr(), size_of::<Stream>() as c_int) };
    if made != 0 {
        return None;
    }
    s.next_in = data.as_ptr();
    s.avail_in = data.len() as c_uint;
    s.next_out = out.as_mut_ptr();
    s.avail_out = size as c_uint;
    const FINISH: c_int = 4;
    const STREAM_END: c_int = 1;
    let done = unsafe { inflate(&mut s, FINISH) } == STREAM_END && s.avail_out == 0;
    unsafe {
        inflateEnd(&mut s);
        if done {
            out.set_len(size);
        }
    }
    done.then_some(out)
}

/// Unpacks gzip data as it comes in from the network.
#[cfg(feature = "kobo")]
pub struct Unpacker {
    /// zlib remembers where it is.
    stream: Box<Stream>,
    room: Vec<u8>,
    done: bool,
}

#[cfg(feature = "kobo")]
impl Default for Unpacker {
    fn default() -> Unpacker {
        let mut stream: Box<Stream> = Box::new(unsafe { std::mem::zeroed() });
        // 16 more than the largest window: gzip.
        let size = size_of::<Stream>() as c_int;
        unsafe { inflateInit2_(&mut *stream, 31, c"1".as_ptr(), size) };
        Unpacker {
            stream,
            room: vec![0; 64 << 10],
            done: false,
        }
    }
}

#[cfg(feature = "kobo")]
impl Unpacker {
    /// Hands what `part` holds to `sink`, until that wants no more: then
    /// false. None when the data is damaged.
    pub fn feed(&mut self, part: &[u8], mut sink: impl FnMut(&[u8]) -> bool) -> Option<bool> {
        let s = &mut *self.stream;
        (s.next_in, s.avail_in) = (part.as_ptr(), part.len() as c_uint);
        while !self.done {
            (s.next_out, s.avail_out) = (self.room.as_mut_ptr(), self.room.len() as c_uint);
            let (code, full) = (unsafe { inflate(s, 0) }, s.avail_out == 0);
            // 1: the end; -5: it needs more to go on.
            if !matches!(code, 0 | 1 | -5) {
                return None;
            }
            self.done = code == 1;
            let made = self.room.len() - s.avail_out as usize;
            if made > 0 && !sink(&self.room[..made]) {
                return Some(false);
            }
            if !full && s.avail_in == 0 || code == -5 {
                break;
            }
        }
        Some(true)
    }

    pub fn complete(&self) -> bool {
        self.done
    }
}

#[cfg(feature = "kobo")]
impl Drop for Unpacker {
    fn drop(&mut self) {
        unsafe { inflateEnd(&mut *self.stream) };
    }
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
}

fn int(b: &[u8], at: usize, len: usize) -> Option<u64> {
    let bytes = b.get(at..at + len)?;
    Some(bytes.iter().rev().fold(0, |n, b| n << 8 | *b as u64))
}

impl Zip {
    pub fn open(path: &Path) -> Result<Zip> {
        let file = File::open(path)?;
        Self::directory(&file)
            .context("not a readable zip archive")
            .map(|entries| Zip {
                file,
                // The last entry of a name counts, as in other readers.
                index: entries
                    .iter()
                    .enumerate()
                    .map(|(i, e)| (e.name.clone(), i))
                    .collect(),
                entries,
            })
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
        let (mut count, mut size, mut at) = (
            int(&tail, end + 10, 2)?,
            int(&tail, end + 12, 4)?,
            int(&tail, end + 16, 4)?,
        );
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
            let (name, extra, note) = (
                int(&d, p + 28, 2)? as usize,
                int(&d, p + 30, 2)? as usize,
                int(&d, p + 32, 2)? as usize,
            );
            let mut e = Entry {
                name: name_text(d.get(p + 46..p + 46 + name)?),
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

    /// Refuses archives with absurdly many or large files.
    pub fn check(&self, entry: u64, total: u64) -> Result<()> {
        if self.entries.len() > 20_000 {
            bail!("too many entries in this ebook");
        }
        let sum = self
            .entries
            .iter()
            .fold(0u64, |n, e| n.saturating_add(e.size));
        if sum > total || self.entries.iter().any(|e| e.size > entry) {
            bail!("this ebook expands beyond the supported size limit");
        }
        Ok(())
    }

    pub fn read(&self, name: &str) -> Result<Vec<u8>> {
        let i = self.index.get(name);
        self.entry(*i.with_context(|| format!("{name} is not in the archive"))?)
    }

    pub fn entry(&self, i: usize) -> Result<Vec<u8>> {
        let e = self.entries.get(i).context("no such entry")?;
        if e.size > 256 << 20 || e.packed > 256 << 20 {
            bail!("{} is too large", e.name);
        }
        if e.locked {
            bail!("the archive is protected with a password");
        }
        let mut head = [0; 30];
        self.file.read_exact_at(&mut head, e.at)?;
        if !head.starts_with(b"PK\x03\x04") {
            bail!("the archive is damaged");
        }
        let skip = 30 + int(&head, 26, 2).unwrap_or(0) + int(&head, 28, 2).unwrap_or(0);
        let mut data = vec![0; e.packed as usize];
        self.file.read_exact_at(&mut data, e.at + skip)?;
        let out = match e.method {
            0 => Some(data),
            8 => unpack(&data, e.size as usize),
            _ => bail!("the archive uses an unknown compression"),
        };
        out.filter(|o| {
            let sum = unsafe { crc32(0, o.as_ptr(), o.len() as c_uint) };
            sum as u32 == e.crc
        })
        .with_context(|| format!("{} is damaged", e.name))
    }
}

/// Names are UTF-8, or else code page 437 (its letters stand in for the rest).
fn name_text(b: &[u8]) -> String {
    const HIGH: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";
    std::str::from_utf8(b).map_or_else(
        |_| {
            b.iter()
                .map(|b| match b {
                    0..=127 => *b as char,
                    _ => HIGH.chars().nth(*b as usize - 128).unwrap_or('?'),
                })
                .collect()
        },
        str::to_string,
    )
}
