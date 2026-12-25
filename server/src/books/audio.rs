//! What sound files say about themselves: ID3 (MP3, WAV), Vorbis comments
//! (FLAC, Ogg) and the boxes of MP4.

use std::fs::File;

use anyhow::{Context, Result, bail};

use super::edit::{Change, description, index, parts};
use super::extract::{Found, date, part, people, some, writers};
use crate::{text, util};

/// Notes by their name in the file, and pictures with their kind; 3 is the
/// front cover.
#[derive(Default)]
struct Tags {
    words: Vec<(String, String)>,
    pictures: Vec<(u64, Vec<u8>)>,
}

/// More than any notes take, pictures included.
const MOST: u64 = 32 << 20;

pub fn read(file: &File) -> Result<Found> {
    let start = part(file, 0, 12)?;
    let mut tags = Tags::default();
    match start.as_slice() {
        [b'I', b'D', b'3', ..] => id3(&part(file, 0, MOST)?, &mut tags),
        [b'f', b'L', b'a', b'C', ..] => flac(file, &mut tags)?,
        [b'O', b'g', b'g', b'S', ..] => ogg(file, &mut tags)?,
        [b'R', b'I', b'F', b'F', ..] => wav(file, &mut tags)?,
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => {
            let end = file.metadata()?.len();
            boxes(file, 0, end, &["moov", "udta", "meta", "ilst"], &mut tags)?;
        }
        _ => {}
    }
    Ok(tags.found())
}

impl Tags {
    fn get(&self, names: &[&str]) -> Option<String> {
        let of = |name: &&str| {
            self.words.iter().find(|w| w.0.eq_ignore_ascii_case(name) && !w.1.trim().is_empty())
        };
        names.iter().find_map(of).map(|w| w.1.clone())
    }

    fn found(mut self) -> Found {
        let one = |names: &[&str]| self.get(names).and_then(|t| some(&t));
        let genre = one(&["TCON", "TCO", "GENRE", "©gen"]).filter(|g| g.contains(char::is_alphabetic));
        let track = one(&["TRCK", "TRK", "TRACKNUMBER", "trkn"]);
        let who =
            one(&["TPE1", "TP1", "ARTIST", "©ART"]).or_else(|| one(&["TPE2", "TP2", "ALBUMARTIST", "aART"]));
        let notes = ["COMM", "COM", "COMMENTS", "COMMENT", "DESCRIPTION", "©cmt", "desc"];
        let change = Change {
            title: one(&["TIT2", "TT2", "TITLE", "©nam"]),
            authors: who.and_then(|w| writers(people(&w))),
            comment: self.get(&notes).map(|t| description(&t)).filter(|t| !t.is_empty()),
            tags: genre.map(|g| parts(&g, ',')),
            series: one(&["TALB", "TAL", "ALBUM", "©alb"]),
            index: track.and_then(|t| index(t.split('/').next()?)),
            publisher: one(&["TPUB", "TPB", "LABEL", "PUBLISHER", "ORGANIZATION"]),
            published: one(&["TDRL", "TDRC", "TDOR", "TYER", "TYE", "DATE", "©day"]).and_then(|d| date(&d)),
            ..Change::default()
        };
        self.pictures.sort_by_key(|p| p.0 != 3);
        Found { change, cover: self.pictures.into_iter().next().map(|p| p.1) }
    }

    /// Notes like "ARTIST=Somebody".
    fn vorbis(&mut self, d: &[u8]) -> Option<()> {
        // First the program that wrote them, then how many there are.
        let (count, mut rest) = chunk(d)?.1.split_first_chunk()?;
        for _ in 0..u32::from_le_bytes(*count).min(10_000) {
            let line;
            (line, rest) = chunk(rest)?;
            let line = String::from_utf8_lossy(line);
            let Some((name, value)) = line.split_once('=') else { continue };
            if name.eq_ignore_ascii_case("METADATA_BLOCK_PICTURE") {
                self.picture(&util::unb64(value)?);
            } else {
                self.words.push((name.into(), value.into()));
            }
        }
        Some(())
    }

    /// FLAC's way to hold a picture.
    fn picture(&mut self, d: &[u8]) -> Option<()> {
        let mime = 8 + big(d, 4, 4)? as usize;
        let words = mime.checked_add(4)?.checked_add(big(d, mime, 4)? as usize)?;
        let data = words.checked_add(20)?;
        let len = big(d, words + 16, 4)? as usize;
        self.pictures.push((big(d, 0, 4)?, d.get(data..data.checked_add(len)?)?.to_vec()));
        Some(())
    }
}

/// Splits off a part that has its length in front, low byte first.
fn chunk(d: &[u8]) -> Option<(&[u8], &[u8])> {
    let (len, rest) = d.split_first_chunk()?;
    rest.split_at_checked(u32::from_le_bytes(*len) as usize)
}

/// A number with its high byte first.
fn big(d: &[u8], at: usize, len: usize) -> Option<u64> {
    Some(d.get(at..at.checked_add(len)?)?.iter().fold(0, |n, b| n << 8 | *b as u64))
}

// --------------------------------------------------------------------- ID3

fn id3(d: &[u8], tags: &mut Tags) {
    // Seven bits in every byte.
    let soft = |d: &[u8], at: usize| {
        let all = d.get(at..at + 4)?;
        Some(all.iter().fold(0, |n, b| n << 7 | (*b & 127) as usize))
    };
    let (Some(version), Some(flags), Some(size)) = (d.get(3), d.get(5), soft(d, 6)) else { return };
    let mut body = d.get(10..).unwrap_or(&[]);
    body = &body[..size.min(body.len())];
    let whole;
    if flags & 0x80 != 0 && *version < 4 {
        whole = joined(body);
        body = &whole;
    }
    let mut at = 0;
    if flags & 0x40 != 0 && *version > 2 {
        at = if *version == 3 {
            big(body, 0, 4).map_or(0, |n| n as usize + 4)
        } else {
            soft(body, 0).unwrap_or(0)
        };
    }
    let (name, head) = if *version == 2 { (3, 6) } else { (4, 10) };
    while let Some(id) = body.get(at..at + name).filter(|i| i[0] != 0) {
        let size = match version {
            2 => big(body, at + 3, 3).map(|n| n as usize),
            3 => big(body, at + 4, 4).map(|n| n as usize),
            _ => soft(body, at + 4),
        };
        let how = if *version == 4 { body.get(at + 9).copied().unwrap_or(0) } else { 0 };
        let packed = *version == 3 && body.get(at + 9).is_some_and(|f| f & 0xc0 != 0) || how & 0x0c != 0;
        let from = at + head;
        let Some(frame) = size.and_then(|s| body.get(from..from.checked_add(s)?)) else { return };
        at = from + frame.len();
        let id = String::from_utf8_lossy(id).into_owned();
        let part;
        let mut frame = frame;
        if how & 1 != 0 {
            frame = frame.get(4..).unwrap_or(&[]);
        }
        if how & 2 != 0 {
            part = joined(frame);
            frame = &part;
        }
        let Some((kind, rest)) = frame.split_first().filter(|_| !packed) else { continue };
        match id.as_str() {
            "APIC" | "PIC" => {
                let mime =
                    if id == "PIC" { Some(3) } else { rest.iter().position(|b| *b == 0).map(|n| n + 1) };
                let Some(rest) = mime.and_then(|n| rest.get(n..)) else { continue };
                if let Some((what, rest)) = rest.split_first() {
                    tags.pictures.push((*what as u64, ended(*kind, rest).1.to_vec()));
                }
            }
            "COMM" | "COM" => {
                let (title, words) = ended(*kind, rest.get(3..).unwrap_or(&[]));
                // Programs leave notes of their own here, all with a title.
                if letters(*kind, title).is_empty() {
                    tags.words.push((id, letters(*kind, words)));
                }
            }
            _ if id.starts_with('T') => tags.words.push((id, letters(*kind, rest))),
            _ => {}
        }
    }
}

/// Takes out the zeros that keep players from mistaking notes for sound.
fn joined(d: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(d.len());
    for (i, b) in d.iter().enumerate() {
        if *b != 0 || i == 0 || d[i - 1] != 0xff {
            out.push(*b);
        }
    }
    out
}

/// Text up to its end mark, and what follows.
fn ended(kind: u8, d: &[u8]) -> (&[u8], &[u8]) {
    let wide = matches!(kind, 1 | 2);
    let at = match wide {
        true => d.as_chunks::<2>().0.iter().position(|p| *p == [0, 0]).map(|n| n * 2),
        false => d.iter().position(|b| *b == 0),
    };
    let Some(at) = at else { return (d, &[]) };
    (&d[..at], &d[at + if wide { 2 } else { 1 }..])
}

/// Several values become "a & b".
fn letters(kind: u8, d: &[u8]) -> String {
    let all = match kind {
        0 => text::decode(d, Some("iso-8859-1")),
        1 if !d.starts_with(&[0xfe, 0xff]) && !d.starts_with(&[0xff, 0xfe]) => {
            text::decode(d, Some("utf-16le"))
        }
        2 => text::decode(d, Some("utf-16be")),
        _ => text::decode(d, Some("utf-8")),
    };
    let all: Vec<&str> =
        all.split('\0').map(|t| t.trim_matches(['\u{feff}', ' '])).filter(|t| !t.is_empty()).collect();
    all.join(" & ")
}

fn wav(file: &File, tags: &mut Tags) -> Result<()> {
    let (mut at, end) = (12, file.metadata()?.len());
    while at + 8 <= end {
        let head = part(file, at, 8)?;
        let size = u32::from_le_bytes(head[4..8].try_into()?) as u64;
        if head[..4].eq_ignore_ascii_case(b"id3 ") {
            id3(&part(file, at + 8, size.min(MOST))?, tags);
        }
        at += 8 + size.next_multiple_of(2);
    }
    Ok(())
}

// ------------------------------------------------------------ FLAC and Ogg

fn flac(file: &File, tags: &mut Tags) -> Result<()> {
    let mut at = 4;
    for _ in 0..1000 {
        let head = part(file, at, 4)?;
        let size = big(&head, 1, 3).context("cut short")?;
        match head[0] & 127 {
            4 => drop(tags.vorbis(&part(file, at + 4, size)?)),
            6 => drop(tags.picture(&part(file, at + 4, size)?)),
            _ => {}
        }
        if head[0] & 128 != 0 {
            break;
        }
        at += 4 + size;
    }
    Ok(())
}

/// The second packet of the first stream has the notes.
fn ogg(file: &File, tags: &mut Tags) -> Result<()> {
    let (mut at, mut stream, mut done, mut packet) = (0, None, 0, vec![]);
    while (packet.len() as u64) < MOST {
        let head = part(file, at, 27 + 255)?;
        if !head.starts_with(b"OggS") || head.len() < 27 {
            bail!("the stream is damaged");
        }
        let lengths = head.get(27..27 + head[26] as usize).context("cut short")?;
        let mut from = at + 27 + lengths.len() as u64;
        at = from + lengths.iter().map(|l| *l as u64).sum::<u64>();
        if *stream.get_or_insert(head[14..18].to_vec()) != head[14..18] {
            continue;
        }
        let body = part(file, from, at - from)?;
        let first = from;
        for l in lengths {
            let piece = body.get((from - first) as usize..).unwrap_or(&[]);
            packet.extend(&piece[..(*l as usize).min(piece.len())]);
            from += *l as u64;
            if *l == 255 {
                continue;
            }
            done += 1;
            if done == 2 {
                let notes = packet.strip_prefix(b"\x03vorbis").or(packet.strip_prefix(b"OpusTags"));
                notes.and_then(|n| tags.vorbis(n));
                return Ok(());
            }
            packet.clear();
        }
    }
    Ok(())
}

// --------------------------------------------------------------------- MP4

/// Goes down the named boxes to the notes.
fn boxes(file: &File, mut at: u64, end: u64, path: &[&str], tags: &mut Tags) -> Result<()> {
    for _ in 0..10_000 {
        if at + 8 > end {
            break;
        }
        let head = part(file, at, 16)?;
        let (mut size, mut skip) = (big(&head, 0, 4).context("cut short")?, 8);
        if size == 1 {
            (size, skip) = (big(&head, 8, 8).context("cut short")?, 16);
        } else if size == 0 {
            size = end - at;
        }
        let to =
            at.checked_add(size).filter(|to| *to <= end && size >= skip).context("the file is damaged")?;
        // "©nam" is written in Latin-1.
        let name: String = head[4..8].iter().map(|b| *b as char).collect();
        match path {
            [] => note(&name, &part(file, at + skip, size - skip)?, tags),
            [first, rest @ ..] if name == *first => {
                // This one has four bytes of its own in front.
                let own = if name == "meta" { 4 } else { 0 };
                return boxes(file, at + skip + own, to, rest, tags);
            }
            _ => {}
        }
        at = to;
    }
    Ok(())
}

fn note(name: &str, d: &[u8], tags: &mut Tags) {
    let (Some(size), Some(kind)) = (big(d, 0, 4), big(d, 8, 4)) else { return };
    let Some(value) = d.get(16..size as usize).filter(|_| d.get(4..8) == Some(b"data")) else { return };
    match name {
        "covr" if !value.is_empty() => tags.pictures.push((3, value.to_vec())),
        "trkn" => tags.words.extend(big(value, 2, 2).map(|n| (name.to_string(), n.to_string()))),
        _ if kind == 1 => tags.words.push((name.into(), String::from_utf8_lossy(value).into_owned())),
        _ => {}
    }
}
