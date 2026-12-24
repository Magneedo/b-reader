//! Reflowable books: EPUB, MOBI/AZW3, FB2, TXT, Markdown and HTML, all read
//! into chapters of `markup::Block`s that the reader lays out.
//!
//! An EPUB is read whole once, to learn its outline. Later openings take the
//! outline from the database and read only the chapters on screen.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::dom::{self, Dom};
use crate::markup::{self, Block, Chapter, Kind, Resolve, Span};
use crate::zip::Zip;

/// Blocks per chapter at most, so none is slow to lay out. Saved places
/// count chapters: do not change it.
const PART: usize = 300;

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
pub struct Toc {
    pub title: String,
    /// Chapter and block the entry points at.
    pub chapter: usize,
    pub block: usize,
    /// Nesting depth, 0 at the top.
    pub depth: usize,
}

/// What the reader needs before it reads any chapter.
#[derive(Clone, Serialize, Deserialize, Default)]
pub struct Outline {
    pub title: String,
    pub author: String,
    pub toc: Vec<Toc>,
    /// Bytes of text in each chapter.
    pub lens: Vec<usize>,
    /// EPUB: the files in reading order, and the first chapter of each.
    pub files: Vec<String>,
    pub firsts: Vec<usize>,
    /// Its files are pages of a set size, and may turn from right to left.
    #[serde(default)]
    pub fixed: bool,
    #[serde(default)]
    pub right_to_left: bool,
    /// What the book calls itself: the key to its fonts.
    #[serde(default)]
    pub id: String,
}

pub struct About {
    pub description: String,
    pub cover: Option<Vec<u8>>,
}

enum Source {
    Epub {
        zip: Zip,
        index: HashMap<String, usize>,
    },
    Folder(PathBuf),
    Memory(HashMap<String, Vec<u8>>),
}

pub struct Book {
    pub outline: Outline,
    source: Source,
    /// Chapters read so far.
    chapters: Vec<OnceLock<Arc<Chapter>>>,
    /// Lower-case text of every chapter, made by the first search.
    lower: OnceLock<Vec<String>>,
}

pub struct Hit {
    pub chapter: usize,
    pub block: usize,
    /// Offset and length in UTF-16 units, as places are saved.
    pub offset: usize,
    pub len: usize,
    pub text: String,
}

pub fn extension(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    let name = name.to_string_lossy().to_lowercase();
    if name.ends_with(".fb2.zip") {
        "fbz".into()
    } else {
        name.rsplit('.').next().unwrap_or("").to_string()
    }
}

pub fn is_flow(ext: &str) -> bool {
    matches!(
        ext,
        "epub"
            | "kepub"
            | "mobi"
            | "azw"
            | "azw3"
            | "prc"
            | "fb2"
            | "fbz"
            | "txt"
            | "md"
            | "markdown"
            | "html"
            | "htm"
            | "xhtml"
    )
}

/// Reads a whole book. The second part is for the library, not the reader.
pub fn load(path: &Path) -> Result<(Book, About)> {
    let ext = extension(path);
    let zipped = matches!(ext.as_str(), "epub" | "kepub" | "fbz");
    if !zipped && std::fs::metadata(path)?.len() > 64 << 20 {
        bail!("ebook file is too large");
    }
    let nothing = || About {
        description: String::new(),
        cover: None,
    };
    let (mut book, about) = match ext.as_str() {
        "epub" | "kepub" => epub(path)?,
        "mobi" | "azw" | "azw3" | "prc" => mobi(&std::fs::read(path)?)?,
        "fb2" => fb2(&std::fs::read(path)?)?,
        "fbz" => {
            let zip = open_zip(path)?;
            let inner = zip.entries.iter().position(|e| e.name.ends_with(".fb2"));
            fb2(&zip.entry(inner.context("no .fb2 inside")?)?)?
        }
        "txt" => (text(&decode(&std::fs::read(path)?)), nothing()),
        "md" | "markdown" => {
            let html = crate::markdown::html(&decode(&std::fs::read(path)?));
            (page(&html, path), nothing())
        }
        "html" | "htm" | "xhtml" => (page(&decode(&std::fs::read(path)?), path), nothing()),
        other => bail!("not a reflowable format: {other}"),
    };
    if book.outline.title.is_empty() {
        let stem = path.file_stem().unwrap_or_default();
        book.outline.title = stem.to_string_lossy().into_owned();
    }
    if book.outline.lens.is_empty() {
        bail!("the book has no text");
    }
    Ok((book, about))
}

/// Opens an EPUB whose outline is known.
pub fn reopen(path: &Path, outline: Outline) -> Result<Book> {
    let zip = open_zip(path)?;
    let index = spine_index(&outline.files);
    let chapters = outline.lens.iter().map(|_| OnceLock::new()).collect();
    Ok(Book {
        outline,
        source: Source::Epub { zip, index },
        chapters,
        lower: OnceLock::new(),
    })
}

impl Book {
    /// The text, for finding places in it.
    pub fn text(&self) -> crate::sync::Text<'_> {
        crate::sync::Text {
            lens: &self.outline.lens,
            firsts: &self.outline.firsts,
            chapter: Box::new(|c| self.chapter(c)),
        }
    }

    /// Whether the outline is worth keeping for the next opening.
    pub fn is_epub(&self) -> bool {
        matches!(self.source, Source::Epub { .. })
    }

    pub fn resource(&self, path: &str) -> Result<Vec<u8>> {
        match &self.source {
            Source::Epub { zip, .. } => zip.read(path),
            // Only names made by `join`, which cannot climb out of the folder.
            Source::Folder(dir) => Ok(std::fs::read(dir.join(path))?),
            Source::Memory(map) => map.get(path).cloned().context("no such resource"),
        }
    }

    pub fn chapter(&self, i: usize) -> Option<Arc<Chapter>> {
        let slot = self.chapters.get(i)?;
        if slot.get().is_none() {
            let Source::Epub { zip, index } = &self.source else {
                return None;
            };
            let firsts = &self.outline.firsts;
            let file = firsts.partition_point(|f| *f <= i).checked_sub(1)?;
            let whole = epub_file(zip, index, &self.outline.files[file]);
            let parts = split(whole, self.outline.fixed);
            for (part, chapter) in parts.into_iter().enumerate() {
                if let Some(slot) = self.chapters.get(firsts[file] + part) {
                    let _ = slot.set(Arc::new(chapter));
                }
            }
        }
        // A file that shrank since the outline was made has fewer chapters.
        Some(slot.get_or_init(Default::default).clone())
    }

    /// Where a link inside the book leads: chapter and block.
    pub fn target(&self, link: &str) -> Option<(usize, usize)> {
        let (file, anchor) = link.strip_prefix('#')?.split_once(':')?;
        if file.is_empty() {
            return self.chapters.iter().enumerate().find_map(|(c, slot)| {
                let block = *slot.get()?.anchors.get(anchor)?;
                Some((c, block))
            });
        }
        let file: usize = file.parse().ok()?;
        let firsts = &self.outline.firsts;
        let first = *firsts.get(file)?;
        let end = firsts.get(file + 1).copied().unwrap_or(self.chapters.len());
        (first..end)
            .find_map(|c| Some((c, *self.chapter(c)?.anchors.get(anchor)?)))
            .or(Some((first, 0)))
    }

    /// Reads every chapter, on all cores.
    fn read_all(&self) {
        let next = std::sync::atomic::AtomicUsize::new(0);
        let relaxed = std::sync::atomic::Ordering::Relaxed;
        std::thread::scope(|s| {
            for _ in 0..workers(self.chapters.len()) {
                s.spawn(|| while self.chapter(next.fetch_add(1, relaxed)).is_some() {});
            }
        });
    }

    /// Every place `q` occurs, up to [`HITS`].
    pub fn search(&self, q: &str) -> Vec<Hit> {
        let q = q.to_lowercase();
        let mut hits = vec![];
        if q.is_empty() {
            return hits;
        }
        let lower = self.lower.get_or_init(|| {
            self.read_all();
            let text = |c: &OnceLock<Arc<Chapter>>| c.get().map(|c| c.text().to_lowercase());
            let texts = self.chapters.iter().map(text);
            texts.map(Option::unwrap_or_default).collect()
        });
        for (c, lower) in lower.iter().enumerate() {
            if !lower.contains(&q) {
                continue;
            }
            let Some(chapter) = self.chapter(c) else {
                continue;
            };
            find(&chapter, c, &q, &mut hits);
            if hits.len() >= HITS {
                break;
            }
        }
        hits
    }
}

/// More matches than these are not looked for.
pub const HITS: usize = 300;

/// Adds the places in chapter number `c` where `q`, in lower case, occurs.
pub fn find(chapter: &Chapter, c: usize, q: &str, hits: &mut Vec<Hit>) {
    if q.is_empty() {
        return;
    }
    for (b, block) in chapter.blocks.iter().enumerate() {
        let text = block.text();
        let lower = text.to_lowercase();
        // Matches arrive in order. Track the original character that produced
        // each boundary, even when lowercasing expands a letter such as İ.
        let mut chars = text.char_indices();
        let mut bytes = 0;
        let mut span = 0..0;
        let mut original = |at| {
            while bytes <= at {
                let (i, c) = chars.next()?;
                bytes += c.to_lowercase().map(char::len_utf8).sum::<usize>();
                span = i..i + c.len_utf8();
            }
            Some(span.clone())
        };
        let ascii = text.is_ascii();
        for (at, _) in lower.match_indices(q) {
            if hits.len() >= HITS {
                return;
            }
            let end = at + q.len();
            let (at, end) = if ascii {
                (at, end)
            } else if let (Some(first), Some(last)) = (original(at), original(end - 1)) {
                (first.start, last.end)
            } else {
                continue;
            };
            let before = text[..at].char_indices().rev().nth(40);
            // From the start of a word on.
            let from = before.map_or(0, |(i, _)| {
                i + text[i..at].find(' ').map_or(0, |space| space + 1)
            });
            let after = text[at..].char_indices().nth(q.chars().count() + 60);
            let to = after.map_or(text.len(), |(i, _)| at + i);
            hits.push(Hit {
                chapter: c,
                block: b,
                offset: text[..at].encode_utf16().count(),
                len: text[at..end].encode_utf16().count(),
                text: text[from..to].replace('\n', " "),
            });
        }
    }
}

fn workers(jobs: usize) -> usize {
    std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .clamp(1, 8)
        .min(jobs)
}

fn open_zip(path: &Path) -> Result<Zip> {
    let zip = Zip::open(path)?;
    zip.check(64 << 20, 256 << 20)?;
    Ok(zip)
}

/// Windows-1252, the encoding of old Western files.
pub fn windows_1252(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| match b {
            0x80..=0x9f => dom::WINDOWS[*b as usize - 0x80],
            _ => *b as char,
        })
        .collect()
}

/// UTF-8 or UTF-16 (by its byte-order mark), else Windows-1252.
pub fn decode(bytes: &[u8]) -> String {
    let wide = |rest: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| unit([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xff, 0xfe, rest @ ..] => wide(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => wide(rest, u16::from_be_bytes),
        _ => {
            let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
            std::str::from_utf8(bytes).map_or_else(|_| windows_1252(bytes), str::to_string)
        }
    }
}

/// Text in the encoding a file names, through the system's converter.
fn convert(bytes: &[u8], label: &str) -> Option<String> {
    use std::ffi::{CString, c_char, c_void};
    #[cfg_attr(target_vendor = "apple", link(name = "iconv"))]
    unsafe extern "C" {
        fn iconv_open(to: *const c_char, from: *const c_char) -> *mut c_void;
        fn iconv(
            converter: *mut c_void,
            from: *mut *const u8,
            from_left: *mut usize,
            to: *mut *mut u8,
            to_left: *mut usize,
        ) -> usize;
        fn iconv_close(converter: *mut c_void) -> i32;
    }
    let label = CString::new(label).ok()?;
    let converter = unsafe { iconv_open(c"UTF-8".as_ptr(), label.as_ptr()) };
    if converter as isize == -1 {
        return None;
    }
    let mut out = vec![0u8; bytes.len() * 4 + 16];
    let (mut from, mut from_left) = (bytes.as_ptr(), bytes.len());
    let (mut to, mut to_left) = (out.as_mut_ptr(), out.len());
    while from_left > 0 {
        let done = unsafe { iconv(converter, &mut from, &mut from_left, &mut to, &mut to_left) };
        if done != usize::MAX || from_left == 0 || to_left < 8 {
            break;
        }
        // A byte that is not in the encoding is left out.
        from = unsafe { from.add(1) };
        from_left -= 1;
    }
    unsafe { iconv_close(converter) };
    out.truncate(out.len() - to_left);
    String::from_utf8(out).ok()
}

/// Resolves `href` against the folder of `base` inside an archive. `..`
/// cannot climb above the root. The fragment is returned separately.
pub fn join(base: &str, href: &str) -> (String, String) {
    let (path, fragment) = href.split_once('#').unwrap_or((href, ""));
    let path = percent_decode(path.split('?').next().unwrap_or(""));
    if path.is_empty() {
        return (base.to_string(), fragment.to_string());
    }
    let mut parts: Vec<&str> = match path.starts_with('/') {
        true => vec![],
        false => base.split('/').collect(),
    };
    parts.pop();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    (parts.join("/"), fragment.to_string())
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = s
            .get(i + 1..i + 3)
            .filter(|_| bytes[i] == b'%')
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(bytes[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn external(href: &str) -> bool {
    ["http://", "https://", "mailto:"]
        .iter()
        .any(|p| href.starts_with(p))
}

/// White space squeezed to single spaces.
pub fn words(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn text_of(dom: &Dom, top: u32, name: &str) -> String {
    dom.find(top, name)
        .map(|n| words(&dom.text(n)))
        .unwrap_or_default()
}

fn spine_index(files: &[String]) -> HashMap<String, usize> {
    let numbered = files.iter().enumerate();
    numbered.map(|(i, f)| (f.clone(), i)).collect()
}

fn epub_file(zip: &Zip, index: &HashMap<String, usize>, file: &str) -> Chapter {
    let text = decode(&zip.read(file).unwrap_or_default());
    markup::parse(
        &text,
        &Resolve {
            image: &|src| join(file, src).0,
            link: &|href| {
                if external(href) {
                    return Some(href.to_string());
                }
                let (path, fragment) = join(file, href);
                index.get(&path).map(|i| format!("#{i}:{fragment}"))
            },
        },
    )
}

/// Cuts a long file into chapters of `PART` blocks, unless it is a page.
fn split(whole: Chapter, page: bool) -> Vec<Chapter> {
    let len = whole.blocks.len().max(1);
    if len <= PART || page {
        return vec![whole];
    }
    let mut parts: Vec<Chapter> = Vec::new();
    parts.resize_with(len.div_ceil(PART), Chapter::default);
    for (anchor, block) in whole.anchors {
        let block = block.min(len - 1);
        parts[block / PART].anchors.insert(anchor, block % PART);
    }
    for (i, block) in whole.blocks.into_iter().enumerate() {
        parts[i / PART].blocks.push(block);
    }
    parts
}

fn len(chapter: &Chapter) -> usize {
    let block = |b: &Block| b.spans.iter().map(|s| s.text.len()).sum::<usize>().max(1);
    chapter.blocks.iter().map(block).sum()
}

fn epub(path: &Path) -> Result<(Book, About)> {
    let zip = open_zip(path)?;
    let container = decode(&zip.read("META-INF/container.xml")?);
    let container = dom::parse_xml(&container);
    let opf_path = container
        .find(0, "rootfile")
        .and_then(|n| container.attr(n, "full-path"))
        .context("container.xml names no package")?;
    let opf = decode(&zip.read(opf_path)?);
    let opf = &dom::parse_xml(&opf);
    let named = |name: &'static str| opf.descendants(0).filter(move |&n| opf.name(n) == name);
    struct Item<'a> {
        path: String,
        properties: &'a str,
        media: &'a str,
    }
    // In the package's order, so the first match is always the same one.
    let manifest: Vec<(&str, Item)> = named("item")
        .filter_map(|n| {
            let item = Item {
                path: join(opf_path, opf.attr(n, "href")?).0,
                properties: opf.attr(n, "properties").unwrap_or(""),
                media: opf.attr(n, "media-type").unwrap_or(""),
            };
            Some((opf.attr(n, "id")?, item))
        })
        .collect();
    let by_id: HashMap<&str, &Item> = manifest.iter().map(|(id, item)| (*id, item)).collect();
    let having = |property: &str| {
        let mut items = manifest.iter().map(|m| &m.1);
        items.find(|i| i.properties.split(' ').any(|p| p == property))
    };
    let files: Vec<String> = named("itemref")
        .filter_map(|n| by_id.get(opf.attr(n, "idref")?).map(|i| i.path.clone()))
        .collect();
    let index = spine_index(&files);
    let fixed = named("meta").any(|n| {
        let layout = opf.attr(n, "property") == Some("rendition:layout");
        layout && opf.text(n).trim() == "pre-paginated"
            || opf.attr(n, "name") == Some("fixed-layout") && opf.attr(n, "content") == Some("true")
    });

    // Files are read on all cores; only what the outline needs is kept.
    let read: Vec<OnceLock<Vec<Chapter>>> = files.iter().map(|_| OnceLock::new()).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..workers(files.len()) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(file) = files.get(i) else { break };
                    let _ = read[i].set(split(epub_file(&zip, &index, file), fixed));
                }
            });
        }
    });
    let mut chapters: Vec<Chapter> = vec![];
    let mut firsts = vec![];
    for file in read {
        firsts.push(chapters.len());
        chapters.extend(file.into_inner().unwrap_or_default());
    }

    let target = |base: &str, href: &str| {
        let (path, fragment) = join(base, href);
        let file = *index.get(&path)?;
        let end = firsts.get(file + 1).copied().unwrap_or(chapters.len());
        let found = (firsts[file]..end)
            .find_map(|c| Some((c, *chapters[c].anchors.get(&fragment)?)))
            .unwrap_or((firsts[file], 0));
        let last = chapters[found.0].blocks.len().saturating_sub(1);
        Some((found.0, found.1.min(last)))
    };
    let mut toc = vec![];
    if let Some(nav) = having("nav") {
        let text = decode(&zip.read(&nav.path).unwrap_or_default());
        let doc = dom::parse(&text);
        let navs: Vec<u32> = doc
            .descendants(0)
            .filter(|&n| doc.name(n) == "nav")
            .collect();
        let of_contents = navs.iter().find(|&&n| {
            let kind = doc.attr(n, "epub:type");
            kind.is_some_and(|t| t.contains("toc"))
        });
        if let Some(top) = of_contents.or(navs.first()) {
            for a in doc.descendants(*top).filter(|&n| doc.name(n) == "a") {
                if let Some((chapter, block)) =
                    doc.attr(a, "href").and_then(|h| target(&nav.path, h))
                {
                    toc.push(Toc {
                        title: words(&doc.text(a)),
                        chapter,
                        block,
                        depth: doc.depth(a, "ol").saturating_sub(1),
                    });
                }
            }
        }
    }
    let ncx = manifest
        .iter()
        .find(|m| m.1.media == "application/x-dtbncx+xml");
    if let (true, Some((_, ncx))) = (toc.is_empty(), ncx) {
        let text = decode(&zip.read(&ncx.path).unwrap_or_default());
        let doc = dom::parse_xml(&text);
        for point in doc.descendants(0).filter(|&n| doc.name(n) == "navPoint") {
            let label = doc.child(point, "navLabel");
            let content = doc.child(point, "content");
            let src = content.and_then(|n| doc.attr(n, "src"));
            if let Some((chapter, block)) = src.and_then(|s| target(&ncx.path, s)) {
                toc.push(Toc {
                    title: label.map_or(String::new(), |n| text_of(&doc, n, "text")),
                    chapter,
                    block,
                    depth: doc.depth(point, "navPoint"),
                });
            }
        }
    }
    if toc.is_empty() {
        toc = headings(&chapters);
    }

    let cover_id = named("meta")
        .find(|&m| opf.attr(m, "name") == Some("cover"))
        .and_then(|m| opf.attr(m, "content"));
    let cover = having("cover-image")
        .or_else(|| cover_id.and_then(|id| by_id.get(id).copied()))
        .and_then(|i| zip.read(&i.path).ok());
    let about = About {
        description: markup::plain(&text_of(opf, 0, "description"))
            .trim()
            .to_string(),
        cover,
    };
    let mut book = ready(
        chapters,
        Source::Epub {
            index: index.clone(),
            zip,
        },
    );
    book.outline.title = text_of(opf, 0, "title");
    book.outline.author = text_of(opf, 0, "creator");
    book.outline.toc = toc;
    book.outline.files = files;
    book.outline.firsts = firsts;
    book.outline.fixed = fixed;
    if fixed {
        let direction = |n| opf.attr(n, "page-progression-direction");
        book.outline.right_to_left = named("spine").any(|n| direction(n) == Some("rtl"));
        let name = named("package").find_map(|n| opf.attr(n, "unique-identifier"));
        let id = named("identifier").find(|&n| opf.attr(n, "id") == name);
        book.outline.id = id.map(|n| opf.text(n)).unwrap_or_default();
    }
    Ok((book, about))
}

/// A book whose chapters are all read.
fn ready(chapters: Vec<Chapter>, source: Source) -> Book {
    Book {
        outline: Outline {
            toc: headings(&chapters),
            lens: chapters.iter().map(len).collect(),
            ..Default::default()
        },
        source,
        chapters: chapters
            .into_iter()
            .map(|c| OnceLock::from(Arc::new(c)))
            .collect(),
        lower: OnceLock::new(),
    }
}

fn text(text: &str) -> Book {
    let text = text.replace("\r\n", "\n");
    let between = if text.contains("\n\n") { "\n\n" } else { "\n" };
    let blocks = text
        .split(between)
        .map(words)
        .filter(|p| !p.is_empty())
        .map(plain_block)
        .collect();
    let all = Chapter {
        blocks,
        ..Default::default()
    };
    single(all, Source::Memory(HashMap::new()))
}

fn plain_block(text: String) -> Block {
    Block {
        spans: vec![Span {
            text,
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// A single HTML page on disk; its pictures are files beside it.
fn page(html: &str, path: &Path) -> Book {
    let chapter = markup::parse(
        html,
        &Resolve {
            image: &|src| match external(src) {
                true => src.to_string(),
                false => join("", src).0,
            },
            link: &|href| match external(href) {
                true => Some(href.into()),
                false => href.strip_prefix('#').map(|f| format!("#:{f}")),
            },
        },
    );
    let folder = path.parent().unwrap_or(Path::new("."));
    single(chapter, Source::Folder(folder.to_path_buf()))
}

fn mobi(file: &[u8]) -> Result<(Book, About)> {
    let book = crate::mobi::read(file)?;
    let text = match book.utf8 {
        true => String::from_utf8_lossy(&book.text).into_owned(),
        false => windows_1252(&book.text),
    };
    // MOBI numbers pictures in decimal (recindex), KF8 in base 32 (kindle:embed:XXXX).
    let image = |src: &str| match src.strip_prefix("kindle:embed:") {
        Some(rest) => u32::from_str_radix(rest.split('?').next().unwrap_or(""), 32)
            .unwrap_or(0)
            .to_string(),
        None => src.trim_start_matches('0').to_string(),
    };
    let chapter = markup::parse(
        &text.replace("<mbp:pagebreak", "<hr data-break=\"1\""),
        &Resolve {
            image: &image,
            link: &|href| external(href).then(|| href.to_string()),
        },
    );
    let about = About {
        cover: book.images.get("1").cloned(),
        description: book.description,
    };
    let mut flow = single(chapter, Source::Memory(book.images));
    flow.outline.title = book.title;
    flow.outline.author = book.author;
    Ok((flow, about))
}

/// Splits one long run of blocks into chapters at top-level headings (and
/// every `PART` blocks), then builds the contents.
fn single(all: Chapter, source: Source) -> Book {
    let is = |k: Kind| move |b: &Block| b.kind == k;
    let top = (1..=3)
        .map(Kind::Heading)
        .find(|k| all.blocks.iter().any(is(*k)))
        .unwrap_or(Kind::Heading(1));
    let mut starts = vec![0];
    let mut last = 0;
    for (i, block) in all.blocks.iter().enumerate().skip(1) {
        let heading = block.kind == top && all.blocks[last..i].iter().any(is(Kind::Text));
        if heading || i - last >= PART {
            starts.push(i);
            last = i;
        }
    }
    let mut chapters: Vec<Chapter> = starts.iter().map(|_| Chapter::default()).collect();
    let end = all.blocks.len().saturating_sub(1);
    let chapter_of = |block: usize| starts.partition_point(|s| *s <= block) - 1;
    for (id, block) in all.anchors {
        let c = chapter_of(block.min(end));
        chapters[c].anchors.insert(id, block.min(end) - starts[c]);
    }
    for (i, block) in all.blocks.into_iter().enumerate() {
        chapters[chapter_of(i)].blocks.push(block);
    }
    ready(chapters, source)
}

fn headings(chapters: &[Chapter]) -> Vec<Toc> {
    let mut toc = vec![];
    for (c, chapter) in chapters.iter().enumerate() {
        for (b, block) in chapter.blocks.iter().enumerate() {
            if let Kind::Heading(level @ 1..=3) = block.kind {
                toc.push(Toc {
                    title: block.text().replace('\n', " "),
                    chapter: c,
                    block: b,
                    depth: level as usize - 1,
                });
            }
        }
    }
    let least = toc.iter().map(|t| t.depth).min().unwrap_or(0);
    toc.iter_mut().for_each(|t| t.depth -= least);
    toc
}

/// Bytes of base64 text; None when it is not base64.
fn unbase64(text: &str) -> Option<Vec<u8>> {
    let (mut out, mut held, mut bits) = (Vec::with_capacity(text.len() * 3 / 4), 0u32, 0);
    for b in text.bytes().filter(|b| !b.is_ascii_whitespace()) {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        held = held << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((held >> bits) as u8);
        }
    }
    Some(out)
}

fn fb2(bytes: &[u8]) -> Result<(Book, About)> {
    // FB2 is often Windows-1251; the XML declaration says so.
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(200)]).to_lowercase();
    let label = head
        .split("encoding=")
        .nth(1)
        .and_then(|s| s.get(1..)?.split(['"', '\'']).next())
        .unwrap_or("utf-8");
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => convert(bytes, label).unwrap_or_else(|| decode(bytes)),
    };
    let doc = dom::parse_xml(text.trim_start_matches('\u{feff}'));
    let root = doc
        .find(0, "FictionBook")
        .context("not a readable FB2 file")?;
    let elements = |n: u32| doc.children(n).filter(|&n| !doc.name(n).is_empty());
    let mut images = HashMap::new();
    let mut chapters = vec![];
    for node in elements(root) {
        match doc.name(node) {
            "binary" => {
                if let (Some(id), Some(data)) = (doc.attr(node, "id"), unbase64(&doc.text(node))) {
                    images.insert(id.to_string(), data);
                }
            }
            "body" => {
                let mut intro = Chapter::default();
                let at = chapters.len();
                for child in elements(node) {
                    if doc.name(child) == "section" {
                        let mut chapter = Chapter::default();
                        fb2_block(&doc, child, (1, 3), 0, false, &mut chapter);
                        chapters.push(chapter);
                    } else {
                        fb2_block(&doc, child, (0, 3), 0, false, &mut intro);
                    }
                }
                if !intro.blocks.is_empty() {
                    chapters.insert(at, intro);
                }
            }
            _ => {}
        }
    }
    chapters.retain(|c| !c.blocks.is_empty());
    let info = doc.find(root, "title-info").unwrap_or(root);
    let author = doc.child(info, "author").map(|a| {
        let names = ["first-name", "middle-name", "last-name"].map(|p| text_of(&doc, a, p));
        words(&names.join(" "))
    });
    let cover = doc.find(info, "coverpage").and_then(|c| {
        let id = doc.descendants(c).find_map(|n| doc.attr(n, "href"))?;
        images.get(id.trim_start_matches('#')).cloned()
    });
    let mut book = ready(chapters, Source::Memory(images));
    book.outline.title = text_of(&doc, info, "book-title");
    book.outline.author = author.unwrap_or_default();
    let about = About {
        description: text_of(&doc, info, "annotation"),
        cover,
    };
    Ok((book, about))
}

/// `level.0` counts enclosing sections, `level.1` enclosing elements.
fn fb2_block(
    doc: &Dom,
    node: u32,
    level: (usize, usize),
    indent: u8,
    quote: bool,
    out: &mut Chapter,
) {
    if level.1 > 128 {
        out.blocks.push(plain_block(doc.text(node)));
        return;
    }
    if let Some(id) = doc.attr(node, "id") {
        let here = out.blocks.len();
        out.anchors.entry(id.to_string()).or_insert(here);
    }
    let paragraph = |kind, style, out: &mut Chapter| {
        let mut spans = vec![];
        fb2_inline(doc, node, level.1, style, None, &mut spans);
        if spans.iter().any(|s| !s.text.trim().is_empty()) {
            out.blocks.push(Block {
                kind,
                spans,
                indent,
                quote,
                src: String::new(),
            });
        }
    };
    let elements = doc.children(node).filter(|&n| !doc.name(n).is_empty());
    match doc.name(node) {
        "p" | "v" => paragraph(Kind::Text, 0, out),
        "subtitle" => paragraph(Kind::Heading(4), 0, out),
        "text-author" => paragraph(Kind::Text, markup::ITALIC, out),
        "title" => {
            let lines: Vec<String> = elements
                .map(|p| doc.text(p).trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
            if !lines.is_empty() {
                out.blocks.push(Block {
                    kind: Kind::Heading([1, 1, 1, 2, 3, 4][level.0.min(5)]),
                    ..plain_block(lines.join("\n"))
                });
            }
        }
        "image" => {
            if let Some(href) = doc.attr(node, "href") {
                out.blocks.push(Block {
                    kind: Kind::Image,
                    src: href.trim_start_matches('#').to_string(),
                    ..Default::default()
                });
            }
        }
        name => {
            let inner = matches!(name, "epigraph" | "cite" | "poem");
            let deeper = (level.0 + (name == "section") as usize, level.1 + 1);
            for child in elements {
                fb2_block(
                    doc,
                    child,
                    deeper,
                    indent + inner as u8,
                    quote || inner,
                    out,
                );
            }
        }
    }
}

/// Adds to the last span when it looks the same.
fn add_text(out: &mut Vec<Span>, text: String, style: u8, link: Option<&str>) {
    match out.last_mut() {
        Some(s) if s.style == style && s.link.as_deref() == link => s.text.push_str(&text),
        _ => out.push(Span {
            text,
            style,
            link: link.map(str::to_string),
        }),
    }
}

fn fb2_inline(
    doc: &Dom,
    node: u32,
    depth: usize,
    style: u8,
    link: Option<&str>,
    out: &mut Vec<Span>,
) {
    if depth > 128 {
        return add_text(out, doc.text(node), style, link);
    }
    for child in doc.children(node) {
        let name = doc.name(child);
        if name.is_empty() {
            let text = doc.node(child).text.replace(['\n', '\r', '\t'], " ");
            add_text(out, text, style, link);
            continue;
        }
        let flag = match name {
            "strong" => markup::BOLD,
            "emphasis" => markup::ITALIC,
            "code" => markup::CODE,
            "sup" => markup::SUP,
            "sub" => markup::SUB,
            "strikethrough" => markup::STRIKE,
            _ => 0,
        };
        let own = doc.attr(child, "href").map(|l| match external(l) {
            true => l.to_string(),
            false => format!("#:{}", l.trim_start_matches('#')),
        });
        fb2_inline(
            doc,
            child,
            depth + 1,
            style | flag,
            own.as_deref().or(link),
            out,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_paths() {
        let (path, anchor) = join("OEBPS/text/ch1.xhtml", "../img/a%20b.png#x");
        assert_eq!((path.as_str(), anchor.as_str()), ("OEBPS/img/a b.png", "x"));
        assert_eq!(join("ch1.xhtml", "../../etc/passwd").0, "etc/passwd");
        let own = ("a/ch1.xhtml".to_string(), "note".to_string());
        assert_eq!(join("a/ch1.xhtml", "#note"), own);
    }

    #[test]
    fn search_keeps_original_positions_after_lowercasing() {
        let book = text("İ 🌊 Kelp and kelp");
        let hits = book.search("kelp");
        let places: Vec<_> = hits.iter().map(|h| (h.offset, h.len)).collect();
        assert_eq!(places, [(5, 4), (14, 4)]);
        assert_eq!(book.search("i")[0].len, 1);
    }

    #[test]
    fn splits_at_headings() {
        let html = "<h1>One</h1><p id=a>first</p><h1>Two</h1><p>second <a href='#a'>back</a></p>";
        let book = page(html, Path::new("/tmp/book.html"));
        let toc: Vec<_> = book
            .outline
            .toc
            .iter()
            .map(|t| (&*t.title, t.chapter))
            .collect();
        assert_eq!(toc, [("One", 0), ("Two", 1)]);
        let link = book.chapter(1).unwrap().blocks[1].spans[1].link.clone();
        assert_eq!(book.target(&link.unwrap()), Some((0, 1)));
    }

    #[test]
    fn reads_fb2() {
        let fb2 = r##"<?xml version="1.0" encoding="windows-1251"?>
<FictionBook xmlns:l="http://www.w3.org/1999/xlink"><description><title-info>
<author><first-name>Ann</first-name><last-name>Author</last-name></author><book-title>The Book</book-title>
</title-info></description><body><section><title><p>Part</p></title><p>Hello <strong>bold</strong> <a l:href="#n1">note</a></p>
<epigraph><p>Quote</p></epigraph></section><section id="n1"><p>Note text</p></section></body>
<binary id="c.png" content-type="image/png">aGk=</binary></FictionBook>"##;
        let (book, _) = super::fb2(fb2.as_bytes()).unwrap();
        let about = (&*book.outline.title, &*book.outline.author);
        assert_eq!(about, ("The Book", "Ann Author"));
        assert_eq!(book.outline.lens.len(), 2);
        let first = book.chapter(0).unwrap();
        assert_eq!(first.blocks[0].kind, Kind::Heading(1));
        assert_eq!(
            book.target(first.blocks[1].spans[3].link.as_ref().unwrap()),
            Some((1, 0))
        );
        assert!(first.blocks[2].quote);
        assert_eq!(book.resource("c.png").unwrap(), b"hi");
    }

    #[test]
    fn reads_old_encodings() {
        assert_eq!(decode(b"caf\xe9 \x93x\x94"), "café “x”");
        assert_eq!(decode(b"\xff\xfeh\0i\0"), "hi");
        assert_eq!(convert(b"\xcf\xf0\xe8", "windows-1251").unwrap(), "При");
    }
}
