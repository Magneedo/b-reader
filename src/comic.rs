//! Comics: CBZ, CBR, CB7, CBT and folders of pictures. ZIP is read in
//! place; the other archives have no random access, so they are unpacked
//! once into the cache.

use std::cmp::Ordering;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::zip::Zip;
use crate::{db, dom};

const LARGEST: u64 = 64 << 20;

enum Pages {
    /// Entries of the archive, in reading order.
    Zip(Zip, Vec<usize>),
    Files(Vec<PathBuf>),
}

pub struct Comic {
    pages: Pages,
    pub title: String,
    pub author: String,
    pub right_to_left: bool,
}

fn is_picture(name: &str) -> bool {
    let lower = name.to_lowercase();
    !lower.rsplit('/').next().unwrap_or("").starts_with('.')
        && !lower.starts_with("__macosx")
        && ["jpg", "jpeg", "png", "gif", "webp", "bmp"]
            .iter()
            .any(|e| lower.strip_suffix(e).is_some_and(|n| n.ends_with('.')))
}

/// Orders names the way people number files: page2 before page10.
fn natural(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let number = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut n = 0u64;
                    while let Some(d) = it.peek().and_then(|c| c.to_digit(10)) {
                        n = n.saturating_mul(10).saturating_add(d as u64);
                        it.next();
                    }
                    n
                };
                match number(&mut a).cmp(&number(&mut b)) {
                    Ordering::Equal => {}
                    other => return other,
                }
            }
            (Some(x), Some(y)) => match x.to_lowercase().cmp(y.to_lowercase()) {
                Ordering::Equal => {
                    a.next();
                    b.next();
                }
                other => return other,
            },
        }
    }
}

/// Unpacks a RAR, 7z or tar archive's pictures into its own cache folder,
/// reused while the archive is unchanged. Other open comics keep their files.
fn unpack(path: &Path) -> Result<(Vec<PathBuf>, Option<Vec<u8>>)> {
    let meta = std::fs::metadata(path)?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let key = format!("{:x}", {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (path, meta.len(), modified).hash(&mut h);
        h.finish()
    });
    let root = db::cache_dir("comics")?;
    // Published folders are always complete; "v2-" keeps older versions'
    // partly written folders from ever matching.
    let dir = root.join(format!("v2-{key}"));
    let index = dir.join("index");
    if !index.exists() {
        // Each attempt extracts into its own staging folder and publishes it
        // whole with one rename, so a failed or losing attempt (another open
        // here or in another process) only ever removes its own files.
        static ATTEMPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let attempt = ATTEMPT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let staging = root.join(format!(".{key}.{}.{attempt}", std::process::id()));
        let _ = std::fs::remove_dir_all(&staging);
        std::fs::create_dir_all(&staging)?;
        let extracted = extract(path, &staging);
        // If another attempt published first, the rename fails (the folder
        // is not empty) and that complete copy is used.
        if extracted.is_ok() {
            let _ = std::fs::rename(&staging, &dir);
        }
        let _ = std::fs::remove_dir_all(&staging);
        extracted?;
    }
    let files = std::fs::read_to_string(&index)?
        .lines()
        .map(|l| dir.join(l))
        .collect();
    Ok((files, std::fs::read(dir.join("ComicInfo.xml")).ok()))
}

/// Writes the pictures, ComicInfo.xml and finally the page index into `dir`.
fn extract(path: &Path, dir: &Path) -> Result<()> {
    let mut names: Vec<(String, String)> = vec![];
    let mut info = None;
    let mut total = 0u64;
    let mut buffer = vec![0u8; 256 << 10];
    crate::archive::entries(path, |name, read| {
        if name.eq_ignore_ascii_case("ComicInfo.xml") {
            let mut text = vec![];
            loop {
                let n = read(&mut buffer)?;
                if n == 0 || text.len() > 1 << 20 {
                    break;
                }
                text.extend_from_slice(&buffer[..n]);
            }
            info = Some(text);
        } else if is_picture(name) {
            let end = name.rsplit('.').next().unwrap_or("jpg");
            let file = format!("{}.{end}", names.len());
            let mut out = File::create(dir.join(&file))?;
            let mut size = 0;
            loop {
                let n = read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                size += n as u64;
                total += n as u64;
                if size > LARGEST || total > 1 << 30 {
                    bail!("comic exceeds the extraction size limit");
                }
                out.write_all(&buffer[..n])?;
            }
            names.push((name.to_string(), file));
        }
        Ok(())
    })?;
    names.sort_by(|a, b| natural(&a.0, &b.0));
    if let Some(info) = info {
        std::fs::write(dir.join("ComicInfo.xml"), info)?;
    }
    let mut out = File::create(dir.join("index"))?;
    for (_, file) in &names {
        writeln!(out, "{file}")?;
    }
    Ok(())
}

/// Opens a comic, unpacking it when its archive needs that.
pub fn open(path: &Path) -> Result<Comic> {
    let (pages, info) = if path.is_dir() {
        let mut files: Vec<PathBuf> = std::fs::read_dir(path)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && is_picture(&p.to_string_lossy()))
            .collect();
        files.sort_by(|a, b| natural(&a.to_string_lossy(), &b.to_string_lossy()));
        let info = std::fs::read(path.join("ComicInfo.xml")).ok();
        (Pages::Files(files), info)
    } else {
        // By content, not extension: many .cbr files are really ZIP.
        let mut magic = [0u8; 2];
        let _ = File::open(path)?.read(&mut magic)?;
        if &magic == b"PK" {
            let zip = Zip::open(path)?;
            if zip.entries.len() > 20_000 {
                bail!("too many entries in this comic");
            }
            let pictures = |&i: &usize| is_picture(&zip.entries[i].name);
            let mut pages: Vec<usize> = (0..zip.entries.len()).filter(pictures).collect();
            pages.sort_by(|a, b| natural(&zip.entries[*a].name, &zip.entries[*b].name));
            let info = zip.read("ComicInfo.xml").ok();
            (Pages::Zip(zip, pages), info)
        } else {
            let (files, info) = unpack(path)?;
            (Pages::Files(files), info)
        }
    };
    let info = crate::book::decode(&info.unwrap_or_default());
    let info = dom::parse_xml(&info);
    let field = |name| {
        let text = info.find(0, name).map(|n| info.text(n));
        text.unwrap_or_default().trim().to_string()
    };
    let (series, number, title) = (field("Series"), field("Number"), field("Title"));
    let comic = Comic {
        pages,
        title: match (series.is_empty(), number.is_empty(), title.is_empty()) {
            (false, false, false) => format!("{series} #{number}: {title}"),
            (false, false, true) => format!("{series} #{number}"),
            (_, _, true) => series,
            _ => title,
        },
        author: field("Writer"),
        right_to_left: field("Manga") == "YesAndRightToLeft",
    };
    if comic.count() == 0 {
        bail!("no pictures inside");
    }
    Ok(comic)
}

impl Comic {
    pub fn count(&self) -> usize {
        match &self.pages {
            Pages::Zip(_, pages) => pages.len(),
            Pages::Files(files) => files.len(),
        }
    }

    pub fn page(&self, i: usize) -> Result<Vec<u8>> {
        let size = match &self.pages {
            Pages::Zip(zip, pages) => zip.entries[*pages.get(i).context("no such page")?].size,
            Pages::Files(files) => std::fs::metadata(files.get(i).context("no such page")?)?.len(),
        };
        if size > LARGEST {
            bail!("comic picture is too large");
        }
        match &self.pages {
            Pages::Zip(zip, pages) => zip.entry(pages[i]),
            Pages::Files(files) => Ok(std::fs::read(&files[i])?),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order() {
        let mut names = vec!["p10.jpg", "p2.jpg", "P1.jpg", "a/p3.jpg"];
        names.sort_by(|a, b| natural(a, b));
        assert_eq!(names, ["a/p3.jpg", "P1.jpg", "p2.jpg", "p10.jpg"]);
    }
}
