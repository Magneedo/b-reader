//! Comics: CBZ, CBR, CB7, CBT and folders of pictures. ZIP is read in
//! place; the other archives have no random access, so they are unpacked
//! once into the cache.

use std::cmp::Ordering;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::db;

enum Pages {
    Zip(PathBuf, Vec<String>),
    Files(Vec<PathBuf>),
}

struct Comic {
    pages: Pages,
    info: Option<String>,
}

static OPEN: Mutex<Vec<Option<Arc<Comic>>>> = Mutex::new(Vec::new());

fn is_picture(name: &str) -> bool {
    let lower = name.to_lowercase();
    !lower.rsplit('/').next().unwrap_or("").starts_with('.')
        && !lower.starts_with("__macosx")
        && ["jpg", "jpeg", "png", "gif", "webp", "bmp"]
            .iter()
            .any(|e| lower.ends_with(&format!(".{e}")))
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
fn unpack(path: &Path, kind: &str) -> Result<(Vec<PathBuf>, Option<String>)> {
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
        let extracted = extract(path, kind, &staging);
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
    Ok((
        files,
        std::fs::read_to_string(dir.join("ComicInfo.xml")).ok(),
    ))
}

/// Writes the pictures, ComicInfo.xml and finally the page index into `dir`.
fn extract(path: &Path, kind: &str, dir: &Path) -> Result<()> {
    let mut names: Vec<(String, String)> = vec![];
    let mut info = None;
    let mut total = 0u64;
    let mut keep = |name: &str, data: &mut dyn Read| -> Result<()> {
        if name.eq_ignore_ascii_case("ComicInfo.xml") {
            let mut text = String::new();
            data.take(1 << 20).read_to_string(&mut text)?;
            info = Some(text);
        } else if is_picture(name) {
            let file = format!(
                "{}.{}",
                names.len(),
                name.rsplit('.').next().unwrap_or("jpg")
            );
            let copied = std::io::copy(
                &mut data.take((64 << 20) + 1),
                &mut File::create(dir.join(&file))?,
            )?;
            total += copied;
            if copied > 64 << 20 || total > 1 << 30 {
                bail!("comic exceeds the extraction size limit");
            }
            names.push((name.to_string(), file));
        }
        Ok(())
    };
    match kind {
        "rar" => {
            let mut archive = unrar::Archive::new(path).open_for_processing()?;
            while let Some(header) = archive.read_header()? {
                let name = header.entry().filename.to_string_lossy().replace('\\', "/");
                archive = if header.entry().is_file()
                    && (is_picture(&name) || name.eq_ignore_ascii_case("ComicInfo.xml"))
                {
                    if header.entry().unpacked_size > 64 << 20 {
                        bail!("comic entry is too large");
                    }
                    let (data, rest) = header.read()?;
                    keep(&name, &mut data.as_slice())?;
                    rest
                } else {
                    header.skip()?
                };
            }
        }
        "7z" => {
            let mut failed = None;
            sevenz_rust2::ArchiveReader::open(path, sevenz_rust2::Password::empty())?
                .for_each_entries(|entry, reader| {
                    if !entry.is_directory()
                        && let Err(e) = keep(&entry.name().replace('\\', "/"), reader)
                    {
                        failed = Some(e);
                        return Ok(false);
                    }
                    std::io::copy(reader, &mut std::io::sink())?;
                    Ok(true)
                })?;
            if let Some(e) = failed {
                return Err(e);
            }
        }
        _ => {
            for entry in tar::Archive::new(File::open(path)?).entries()? {
                let mut entry = entry?;
                let name = entry.path()?.to_string_lossy().into_owned();
                keep(&name, &mut entry)?;
            }
        }
    }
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

fn load(path: &Path) -> Result<Comic> {
    if path.is_dir() {
        let mut files: Vec<PathBuf> = std::fs::read_dir(path)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && is_picture(&p.to_string_lossy()))
            .collect();
        files.sort_by(|a, b| natural(&a.to_string_lossy(), &b.to_string_lossy()));
        return Ok(Comic {
            pages: Pages::Files(files),
            info: std::fs::read_to_string(path.join("ComicInfo.xml")).ok(),
        });
    }
    // By content, not extension: many .cbr files are really ZIP.
    let mut magic = [0u8; 8];
    let _ = File::open(path)?.read(&mut magic)?;
    let comic = if magic.starts_with(b"PK") {
        let mut zip = zip::ZipArchive::new(File::open(path)?)?;
        if zip.len() > 20_000 {
            bail!("too many entries in this comic");
        }
        let mut names: Vec<String> = zip
            .file_names()
            .filter_map(|n| n.ok())
            .filter(|n| is_picture(n))
            .map(|n| n.into_owned())
            .collect();
        names.sort_by(|a, b| natural(a, b));
        let info = zip.by_name("ComicInfo.xml").ok().and_then(|mut f| {
            let mut s = String::new();
            f.by_ref()
                .take(1 << 20)
                .read_to_string(&mut s)
                .ok()
                .map(|_| s)
        });
        Comic {
            pages: Pages::Zip(path.to_path_buf(), names),
            info,
        }
    } else {
        let kind = if magic.starts_with(b"Rar!") {
            "rar"
        } else if magic.starts_with(b"7z\xbc\xaf") {
            "7z"
        } else {
            "tar"
        };
        let (files, info) = unpack(path, kind)?;
        Comic {
            pages: Pages::Files(files),
            info,
        }
    };
    Ok(comic)
}

impl Comic {
    fn len(&self) -> usize {
        match &self.pages {
            Pages::Zip(_, names) => names.len(),
            Pages::Files(files) => files.len(),
        }
    }

    fn page(&self, i: usize) -> Result<Vec<u8>> {
        match &self.pages {
            Pages::Zip(path, names) => {
                let mut zip = zip::ZipArchive::new(File::open(path)?)?;
                let mut file = zip.by_name(names.get(i).context("no such page")?)?;
                if file.size() > 64 << 20 {
                    bail!("comic picture is too large");
                }
                let mut out = vec![];
                file.by_ref().take((64 << 20) + 1).read_to_end(&mut out)?;
                if out.len() > 64 << 20 {
                    bail!("comic picture is too large");
                }
                Ok(out)
            }
            Pages::Files(files) => {
                let path = files.get(i).context("no such page")?;
                if std::fs::metadata(path)?.len() > 64 << 20 {
                    bail!("comic picture is too large");
                }
                Ok(std::fs::read(path)?)
            }
        }
    }

    /// A ComicInfo.xml field.
    fn field(&self, name: &str) -> String {
        let Some(doc) = self
            .info
            .as_deref()
            .and_then(|i| roxmltree::Document::parse(i).ok())
        else {
            return String::new();
        };
        doc.descendants()
            .find(|n| n.tag_name().name() == name)
            .and_then(|n| n.text())
            .unwrap_or("")
            .trim()
            .to_string()
    }

    fn title(&self) -> String {
        match (
            self.field("Series"),
            self.field("Number"),
            self.field("Title"),
        ) {
            (s, n, t) if !s.is_empty() && !n.is_empty() && !t.is_empty() => {
                format!("{s} #{n}: {t}")
            }
            (s, n, _) if !s.is_empty() && !n.is_empty() => format!("{s} #{n}"),
            (s, _, t) => {
                if t.is_empty() {
                    s
                } else {
                    t
                }
            }
        }
    }
}

pub fn open(path: &Path) -> Result<Value> {
    let comic = load(path)?;
    if comic.len() == 0 {
        bail!("no pictures inside");
    }
    let info = json!({
        "engine": "comic", "pages": comic.len(), "title": comic.title(), "author": comic.field("Writer"),
        "rtl": comic.field("Manga") == "YesAndRightToLeft",
    });
    let mut open = OPEN.lock().unwrap();
    open.push(Some(Arc::new(comic)));
    let mut info = info;
    info["h"] = json!(open.len() - 1);
    Ok(info)
}

/// Title, writer and the first page, for the library.
pub fn describe(path: &Path) -> Result<(String, String, Vec<u8>)> {
    let comic = load(path)?;
    if comic.len() == 0 {
        bail!("no pictures inside");
    }
    Ok((comic.title(), comic.field("Writer"), comic.page(0)?))
}

pub fn page(h: i64, i: usize) -> Result<Vec<u8>> {
    let comic = OPEN
        .lock()
        .unwrap()
        .get(h as usize)
        .cloned()
        .flatten()
        .context("comic is closed")?;
    comic.page(i)
}

pub fn close(h: i64) -> Value {
    if let Some(slot) = OPEN.lock().unwrap().get_mut(h as usize) {
        *slot = None;
    }
    json!({})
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
