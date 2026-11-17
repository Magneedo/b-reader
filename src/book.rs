//! Reflowable books: EPUB, MOBI/AZW3, FB2, TXT, Markdown and HTML, all read
//! into chapters of `html::Block`s that the Flutter side lays out.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Value, json};

use crate::html::{self, Block, Chapter, Resolve, Span};

#[derive(Serialize, Clone)]
pub struct Toc {
    pub t: String,
    /// Chapter and block the entry points at.
    pub c: usize,
    pub b: usize,
    /// Nesting depth, 0 at the top.
    pub d: usize,
}

enum Resources {
    Zip(PathBuf),
    Dir(PathBuf),
    Mem(HashMap<String, Vec<u8>>),
}

pub struct Flow {
    pub title: String,
    pub author: String,
    pub description: String,
    pub cover: Option<Vec<u8>>,
    pub toc: Vec<Toc>,
    pub chapters: Vec<Chapter>,
    resources: Resources,
}

impl Flow {
    fn resource(&self, path: &str) -> Result<Vec<u8>> {
        match &self.resources {
            Resources::Zip(zip) => zip_read(&mut open_zip(zip)?, path),
            // Only names produced by `join`, which cannot climb out of the folder.
            Resources::Dir(dir) => Ok(std::fs::read(dir.join(path))?),
            Resources::Mem(map) => map.get(path).cloned().context("no such resource"),
        }
    }
}

static OPEN: Mutex<Vec<Option<Arc<Flow>>>> = Mutex::new(Vec::new());

pub(crate) fn get(h: i64) -> Result<Arc<Flow>> {
    OPEN.lock()
        .unwrap()
        .get(h as usize)
        .cloned()
        .flatten()
        .context("book is closed")
}

/// Loads the book and returns its handle with what the reader needs up front.
pub fn open(path: &Path) -> Result<Value> {
    let flow = Arc::new(load(path)?);
    let info = json!({
        "engine": "flow", "title": flow.title, "author": flow.author, "toc": flow.toc,
        "lens": flow.chapters.iter().map(|c| c.blocks.iter().map(|b| b.text().len().max(1)).sum::<usize>()).collect::<Vec<_>>(),
    });
    let mut open = OPEN.lock().unwrap();
    open.push(Some(flow));
    let mut info = info;
    info["h"] = json!(open.len() - 1);
    Ok(info)
}

pub fn close(h: i64) -> Value {
    if let Some(slot) = OPEN.lock().unwrap().get_mut(h as usize) {
        *slot = None;
    }
    json!({})
}

pub fn chapter(h: i64, i: usize) -> Result<Value> {
    let flow = get(h)?;
    Ok(serde_json::to_value(
        flow.chapters.get(i).context("no such chapter")?,
    )?)
}

pub fn resource(h: i64, path: &str) -> Result<Vec<u8>> {
    get(h)?.resource(path)
}

/// Every place `q` occurs: chapter, block, UTF-16 offset in the block and the text around it.
pub fn search(h: i64, q: &str) -> Result<Value> {
    let flow = get(h)?;
    let q = q.to_lowercase();
    let mut hits = vec![];
    if q.is_empty() {
        return Ok(json!(hits));
    }
    for (c, chapter) in flow.chapters.iter().enumerate() {
        for (b, block) in chapter.blocks.iter().enumerate() {
            let text = block.text();
            let lower = text.to_lowercase();
            // Lowercasing can change byte lengths; then offsets would be wrong.
            if lower.len() != text.len() {
                continue;
            }
            for (at, _) in lower.match_indices(&q) {
                let from = text[..at]
                    .char_indices()
                    .rev()
                    .nth(40)
                    .map_or(0, |(i, _)| i);
                let to = text[at..]
                    .char_indices()
                    .nth(q.chars().count() + 60)
                    .map_or(text.len(), |(i, _)| at + i);
                hits.push(json!({
                    "c": c, "b": b, "o": text[..at].encode_utf16().count(),
                    "n": text[at..at + q.len()].encode_utf16().count(), "x": text[from..to].replace('\n', " "),
                }));
                if hits.len() >= 300 {
                    return Ok(json!(hits));
                }
            }
        }
    }
    Ok(json!(hits))
}

pub fn extension(path: &Path) -> String {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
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

pub fn load(path: &Path) -> Result<Flow> {
    if matches!(extension(path).as_str(), "epub" | "kepub" | "fbz") {
        validate_archive(path)?;
    } else if std::fs::metadata(path)?.len() > 64 << 20 {
        bail!("ebook file is too large");
    }
    let stem = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let mut flow = match extension(path).as_str() {
        "epub" | "kepub" => epub(path)?,
        "mobi" | "azw" | "azw3" | "prc" => mobi(path)?,
        "fb2" => fb2(&std::fs::read(path)?)?,
        "fbz" => {
            let mut zip = open_zip(path)?;
            let name = zip
                .file_names()
                .filter_map(|n| n.ok())
                .find(|n| n.ends_with(".fb2"))
                .context("no .fb2 inside")?
                .into_owned();
            fb2(&zip_read(&mut zip, &name)?)?
        }
        "txt" => {
            let text = decode(&std::fs::read(path)?);
            let blank_lines = text.contains("\n\n") || text.contains("\r\n\r\n");
            let blocks = text
                .split(if blank_lines { "\n\n" } else { "\n" })
                .flat_map(|p| {
                    if blank_lines {
                        p.split("\r\n\r\n").collect::<Vec<_>>()
                    } else {
                        vec![p]
                    }
                })
                .map(|p| p.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|p| !p.is_empty())
                .map(|t| Block {
                    k: "p",
                    s: vec![Span {
                        t,
                        ..Default::default()
                    }],
                    ..Default::default()
                })
                .collect();
            single(
                Chapter {
                    blocks,
                    ..Default::default()
                },
                Resources::Mem(HashMap::new()),
            )
        }
        "md" | "markdown" => {
            let text = decode(&std::fs::read(path)?);
            let mut out = String::new();
            pulldown_cmark::html::push_html(
                &mut out,
                pulldown_cmark::Parser::new_ext(&text, pulldown_cmark::Options::all()),
            );
            page(&out, path)
        }
        "html" | "htm" | "xhtml" => page(&decode(&std::fs::read(path)?), path),
        other => bail!("not a reflowable format: {other}"),
    };
    if flow.title.is_empty() {
        flow.title = stem;
    }
    if flow.chapters.is_empty() {
        bail!("the book has no text");
    }
    Ok(flow)
}

/// UTF-8 (with or without a byte-order mark), else Windows-1252.
fn decode(bytes: &[u8]) -> String {
    let (text, _, bad) = encoding_rs::UTF_8.decode(bytes);
    if bad {
        encoding_rs::WINDOWS_1252.decode(bytes).0.into_owned()
    } else {
        text.into_owned()
    }
}

/// Resolves `href` against the folder of `base` inside an archive. `..`
/// cannot climb above the root. The fragment is returned separately.
fn join(base: &str, href: &str) -> (String, String) {
    let (path, fragment) = href.split_once('#').unwrap_or((href, ""));
    let path = path.split('?').next().unwrap_or("");
    let path = percent_decode(path);
    let mut parts: Vec<&str> = if path.starts_with('/') {
        vec![]
    } else {
        base.split('/').collect()
    };
    parts.pop();
    if path.is_empty() {
        return (base.to_string(), fragment.to_string());
    }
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
        let hex = (bytes[i] == b'%')
            .then(|| {
                s.get(i + 1..i + 3)
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
            })
            .flatten();
        out.push(hex.unwrap_or(bytes[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn external(href: &str) -> bool {
    ["http://", "https://", "mailto:"]
        .iter()
        .any(|p| href.starts_with(p))
}

pub(crate) fn validate_archive(path: &Path) -> Result<()> {
    let mut zip = zip::ZipArchive::new(File::open(path)?)?;
    let mut total = 0u64;
    if zip.len() > 20_000 {
        bail!("too many entries in this ebook");
    }
    for i in 0..zip.len() {
        let entry = zip.by_index(i)?;
        total = total.saturating_add(entry.size());
        if entry.size() > 64 << 20 || total > 256 << 20 {
            bail!("this ebook expands beyond the supported size limit");
        }
    }
    Ok(())
}

fn open_zip(path: &Path) -> Result<zip::ZipArchive<File>> {
    Ok(zip::ZipArchive::new(File::open(path)?)?)
}

fn zip_read(zip: &mut zip::ZipArchive<File>, name: &str) -> Result<Vec<u8>> {
    let mut file = zip
        .by_name(name)
        .with_context(|| format!("{name} is not in the archive"))?;
    let limit = 64 << 20;
    if file.size() > limit {
        bail!("ebook entry is too large");
    }
    let mut out = Vec::with_capacity(file.size() as usize);
    file.by_ref().take(limit + 1).read_to_end(&mut out)?;
    if out.len() as u64 > limit {
        bail!("ebook entry is too large");
    }
    Ok(out)
}

fn xml(text: &str) -> Result<roxmltree::Document<'_>> {
    Ok(roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    )?)
}

fn child_text(node: roxmltree::Node, name: &str) -> String {
    node.descendants()
        .find(|n| n.tag_name().name() == name)
        .map(|n| {
            n.descendants()
                .filter(|t| t.is_text())
                .filter_map(|t| t.text())
                .collect::<String>()
        })
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn epub(path: &Path) -> Result<Flow> {
    let mut zip = open_zip(path)?;
    let container = decode(&zip_read(&mut zip, "META-INF/container.xml")?);
    let opf_path = xml(&container)?
        .descendants()
        .find(|n| n.tag_name().name() == "rootfile")
        .and_then(|n| n.attribute("full-path"))
        .context("container.xml names no package")?
        .to_string();
    let opf_text = decode(&zip_read(&mut zip, &opf_path)?);
    let opf = xml(&opf_text)?;
    let root = opf.root_element();
    let named = |name: &'static str| {
        root.descendants()
            .filter(move |n| n.tag_name().name() == name)
    };
    if named("meta").any(|m| {
        m.attribute("property") == Some("rendition:layout")
            && m.text().map(str::trim) == Some("pre-paginated")
    }) {
        bail!("fixed layout");
    }
    // Manifest id → (path in the archive, properties).
    let manifest: HashMap<&str, (String, &str, &str)> = named("item")
        .filter_map(|i| {
            Some((
                i.attribute("id")?,
                (
                    join(&opf_path, i.attribute("href")?).0,
                    i.attribute("properties").unwrap_or(""),
                    i.attribute("media-type").unwrap_or(""),
                ),
            ))
        })
        .collect();
    let spine: Vec<String> = named("itemref")
        .filter_map(|i| manifest.get(i.attribute("idref")?).map(|m| m.0.clone()))
        .collect();
    let index: HashMap<&str, usize> = spine
        .iter()
        .enumerate()
        .map(|(i, p)| (p.as_str(), i))
        .collect();

    let mut chapters = Vec::with_capacity(spine.len());
    for item in &spine {
        let text = decode(&zip_read(&mut zip, item).unwrap_or_default());
        chapters.push(html::parse(
            &text,
            &Resolve {
                image: &|src| join(item, src).0,
                link: &|href| {
                    if external(href) {
                        return Some(href.to_string());
                    }
                    let (path, fragment) = join(item, href);
                    index.get(path.as_str()).map(|i| format!("#{i}:{fragment}"))
                },
            },
        ));
    }
    let target = |base: &str, href: &str| {
        let (path, fragment) = join(base, href);
        let c = *index.get(path.as_str())?;
        Some((c, chapters[c].anchors.get(&fragment).copied().unwrap_or(0)))
    };

    let mut toc = vec![];
    let nav = manifest
        .values()
        .find(|m| m.1.split(' ').any(|p| p == "nav"));
    let ncx = manifest
        .values()
        .find(|m| m.2 == "application/x-dtbncx+xml");
    if let Some((nav_path, ..)) = nav {
        let doc =
            dom_query::Document::from(decode(&zip_read(&mut zip, nav_path).unwrap_or_default()));
        let navs = doc.select("nav");
        let nav = navs
            .nodes()
            .iter()
            .find(|n| n.attr("epub:type").is_some_and(|t| t.contains("toc")))
            .or(navs.nodes().first())
            .cloned();
        for a in nav
            .iter()
            .flat_map(|n| n.descendants())
            .filter(|n| n.has_name("a"))
        {
            let depth = a
                .ancestors_it(None)
                .filter(|n| n.has_name("ol"))
                .count()
                .saturating_sub(1);
            let title = a.text().split_whitespace().collect::<Vec<_>>().join(" ");
            if let Some((c, b)) = a.attr("href").and_then(|h| target(nav_path, &h)) {
                toc.push(Toc {
                    t: title,
                    c,
                    b,
                    d: depth,
                });
            }
        }
    }
    if let (true, Some((ncx_path, ..))) = (toc.is_empty(), ncx) {
        let text = decode(&zip_read(&mut zip, ncx_path).unwrap_or_default());
        if let Ok(doc) = xml(&text) {
            for point in doc
                .descendants()
                .filter(|n| n.tag_name().name() == "navPoint")
            {
                let depth = point
                    .ancestors()
                    .filter(|n| n.tag_name().name() == "navPoint")
                    .count()
                    - 1;
                let label = point
                    .children()
                    .find(|n| n.tag_name().name() == "navLabel")
                    .map(|n| child_text(n, "text"))
                    .unwrap_or_default();
                let src = point
                    .children()
                    .find(|n| n.tag_name().name() == "content")
                    .and_then(|n| n.attribute("src"));
                if let Some((c, b)) = src.and_then(|s| target(ncx_path, s)) {
                    toc.push(Toc {
                        t: label,
                        c,
                        b,
                        d: depth,
                    });
                }
            }
        }
    }

    let cover_id = named("meta")
        .find(|m| m.attribute("name") == Some("cover"))
        .and_then(|m| m.attribute("content"));
    let cover = manifest
        .values()
        .find(|m| m.1.split(' ').any(|p| p == "cover-image"))
        .or_else(|| cover_id.and_then(|id| manifest.get(id)))
        .and_then(|m| zip_read(&mut zip, &m.0).ok());
    let mut flow = Flow {
        title: child_text(root, "title"),
        author: child_text(root, "creator"),
        description: html::parse(
            &child_text(root, "description"),
            &Resolve {
                image: &|s| s.into(),
                link: &|_| None,
            },
        )
        .text()
        .trim()
        .to_string(),
        cover,
        toc,
        chapters,
        resources: Resources::Zip(path.to_path_buf()),
    };
    if flow.toc.is_empty() {
        flow.toc = headings(&flow.chapters);
    }
    split_epub(&mut flow);
    Ok(flow)
}

/// Bound UI layout work while preserving TOC and internal-link targets.
fn split_epub(flow: &mut Flow) {
    if flow.chapters.iter().all(|c| c.blocks.len() <= 300) {
        return;
    }
    let old = std::mem::take(&mut flow.chapters);
    let mut bases = Vec::new();
    let mut total = 0;
    for c in &old {
        bases.push(total);
        total += c.blocks.len().max(1).div_ceil(300);
    }
    let lengths: Vec<_> = old.iter().map(|c| c.blocks.len()).collect();
    let anchors: Vec<_> = old.iter().map(|c| c.anchors.clone()).collect();
    for (original, chapter) in old.into_iter().enumerate() {
        let chunks = chapter.blocks.len().max(1).div_ceil(300);
        let mut parts: Vec<_> = (0..chunks).map(|_| Chapter::default()).collect();
        for (anchor, block) in chapter.anchors {
            let block = block.min(lengths[original].saturating_sub(1));
            let part = (block / 300).min(chunks - 1);
            parts[part].anchors.insert(anchor, block - part * 300);
        }
        for (i, mut block) in chapter.blocks.into_iter().enumerate() {
            for span in &mut block.s {
                if let Some((c, fragment)) = span
                    .a
                    .as_deref()
                    .and_then(|a| a.strip_prefix('#'))
                    .and_then(|a| a.split_once(':'))
                    && let Ok(c) = c.parse::<usize>()
                    && c < bases.len()
                {
                    let b = anchors[c]
                        .get(fragment)
                        .copied()
                        .unwrap_or(0)
                        .min(lengths[c].saturating_sub(1));
                    span.a = Some(format!("#{}:{fragment}", bases[c] + b / 300));
                }
            }
            parts[i / 300].blocks.push(block);
        }
        debug_assert_eq!(flow.chapters.len(), bases[original]);
        flow.chapters.extend(parts);
    }
    for toc in &mut flow.toc {
        toc.b = toc.b.min(lengths[toc.c].saturating_sub(1));
        toc.c = bases[toc.c] + toc.b / 300;
        toc.b %= 300;
    }
}

/// A single HTML page on disk; its pictures are files beside it.
fn page(text: &str, path: &Path) -> Flow {
    let chapter = html::parse(
        text,
        &Resolve {
            image: &|src| {
                if external(src) {
                    src.to_string()
                } else {
                    join("", src).0
                }
            },
            link: &|href| {
                if external(href) {
                    Some(href.into())
                } else {
                    href.strip_prefix('#').map(|f| format!("#~{f}"))
                }
            },
        },
    );
    single(
        chapter,
        Resources::Dir(path.parent().unwrap_or(Path::new(".")).to_path_buf()),
    )
}

fn mobi(path: &Path) -> Result<Flow> {
    let book = mobi::Mobi::from_path(path)
        .map_err(|e| anyhow::anyhow!("not a readable MOBI file: {e}"))?;
    if !matches!(book.encryption(), mobi::headers::Encryption::No) {
        bail!("this book is DRM-protected");
    }
    let text = book.content_as_string_lossy();
    let records = book.raw_records();
    let images: HashMap<String, Vec<u8>> = records
        .range(book.metadata.mobi.first_image_index as usize..)
        .iter()
        .enumerate()
        .filter(|(_, r)| is_image(r.content))
        .map(|(i, r)| ((i + 1).to_string(), r.content.to_vec()))
        .collect();
    // MOBI numbers pictures in decimal (recindex), KF8 in base 32 (kindle:embed:XXXX).
    let image = |src: &str| match src.strip_prefix("kindle:embed:") {
        Some(rest) => u32::from_str_radix(rest.split('?').next().unwrap_or(""), 32)
            .unwrap_or(0)
            .to_string(),
        None => src.trim_start_matches('0').to_string(),
    };
    let chapter = html::parse(
        &text.replace("<mbp:pagebreak", "<hr data-break=\"1\""),
        &Resolve {
            image: &image,
            link: &|href| external(href).then(|| href.to_string()),
        },
    );
    let cover = images.get("1").cloned();
    let mut flow = single(chapter, Resources::Mem(images));
    flow.title = book.title();
    flow.author = book.author().unwrap_or_default();
    flow.description = book.description().unwrap_or_default();
    flow.cover = cover;
    Ok(flow)
}

fn is_image(b: &[u8]) -> bool {
    b.starts_with(&[0xff, 0xd8])
        || b.starts_with(b"\x89PNG")
        || b.starts_with(b"GIF8")
        || b.starts_with(b"BM")
}

/// Splits one long run of blocks into chapters at top-level headings (and
/// every 300 blocks, so no chapter is slow to lay out), then builds the contents.
fn single(all: Chapter, resources: Resources) -> Flow {
    let top = ["h1", "h2", "h3"]
        .into_iter()
        .find(|k| all.blocks.iter().any(|b| b.k == *k))
        .unwrap_or("h1");
    let mut starts = vec![0];
    for (i, block) in all.blocks.iter().enumerate() {
        let last = *starts.last().unwrap();
        if i > last
            && ((block.k == top && all.blocks[last..i].iter().any(|b| b.k == "p"))
                || i - last >= 300)
        {
            starts.push(i);
        }
    }
    let mut chapters: Vec<Chapter> = starts.iter().map(|_| Chapter::default()).collect();
    let chapter_of = |block: usize| starts.partition_point(|s| *s <= block).saturating_sub(1);
    for (id, block) in all.anchors {
        let c = chapter_of(block.min(all.blocks.len().saturating_sub(1)));
        chapters[c].anchors.insert(id, block - starts[c]);
    }
    for (i, block) in all.blocks.into_iter().enumerate() {
        chapters[chapter_of(i)].blocks.push(block);
    }
    link_anchors(&mut chapters);
    Flow {
        title: String::new(),
        author: String::new(),
        description: String::new(),
        cover: None,
        toc: headings(&chapters),
        chapters,
        resources,
    }
}

/// Rewrites `#~id` links (same-document anchors) to `#chapter:id`.
fn link_anchors(chapters: &mut [Chapter]) {
    let home: HashMap<String, usize> = chapters
        .iter()
        .enumerate()
        .flat_map(|(c, ch)| ch.anchors.keys().map(move |id| (id.clone(), c)))
        .collect();
    for span in chapters
        .iter_mut()
        .flat_map(|c| &mut c.blocks)
        .flat_map(|b| &mut b.s)
    {
        if let Some(id) = span.a.as_deref().and_then(|a| a.strip_prefix("#~")) {
            span.a = home.get(id).map(|c| format!("#{c}:{id}"));
        }
    }
}

fn headings(chapters: &[Chapter]) -> Vec<Toc> {
    let mut toc = vec![];
    for (c, chapter) in chapters.iter().enumerate() {
        for (b, block) in chapter.blocks.iter().enumerate() {
            let depth = match block.k {
                "h1" => 0,
                "h2" => 1,
                "h3" => 2,
                _ => continue,
            };
            toc.push(Toc {
                t: block.text().replace('\n', " "),
                c,
                b,
                d: depth,
            });
        }
    }
    let least = toc.iter().map(|t| t.d).min().unwrap_or(0);
    toc.iter_mut().for_each(|t| t.d -= least);
    toc
}

fn fb2(bytes: &[u8]) -> Result<Flow> {
    // FB2 is often Windows-1251; the XML declaration says so.
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(200)]).to_lowercase();
    let label = head
        .split("encoding=")
        .nth(1)
        .and_then(|s| s.get(1..))
        .and_then(|s| s.split(['"', '\'']).next())
        .unwrap_or("utf-8");
    let text = encoding_rs::Encoding::for_label(label.as_bytes())
        .unwrap_or(encoding_rs::UTF_8)
        .decode(bytes)
        .0;
    let doc = xml(&text)?;
    let root = doc.root_element();
    let mut images = HashMap::new();
    let mut chapters = vec![];
    for node in root.children().filter(|n| n.is_element()) {
        match node.tag_name().name() {
            "binary" => {
                use base64::Engine;
                let data: String = node.text().unwrap_or("").split_whitespace().collect();
                if let (Some(id), Ok(data)) = (
                    node.attribute("id"),
                    base64::engine::general_purpose::STANDARD.decode(data),
                ) {
                    images.insert(id.to_string(), data);
                }
            }
            "body" => {
                let mut intro = Chapter::default();
                for child in node.children().filter(|n| n.is_element()) {
                    if child.tag_name().name() == "section" {
                        let mut chapter = Chapter::default();
                        fb2_block(child, 1, 0, false, &mut chapter);
                        chapters.push(chapter);
                    } else {
                        fb2_block(child, 0, 0, false, &mut intro);
                    }
                }
                if !intro.blocks.is_empty() {
                    chapters.insert(
                        chapters.len().saturating_sub(
                            node.children()
                                .filter(|n| n.tag_name().name() == "section")
                                .count(),
                        ),
                        intro,
                    );
                }
            }
            _ => {}
        }
    }
    chapters.retain(|c| !c.blocks.is_empty());
    link_anchors(&mut chapters);
    let info = root
        .descendants()
        .find(|n| n.tag_name().name() == "title-info")
        .unwrap_or(root);
    let author = info
        .children()
        .find(|n| n.tag_name().name() == "author")
        .map(|a| {
            ["first-name", "middle-name", "last-name"]
                .iter()
                .map(|p| child_text(a, p))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        });
    let cover = info
        .descendants()
        .find(|n| n.tag_name().name() == "coverpage")
        .and_then(|c| {
            c.descendants().find_map(|n| {
                n.attributes()
                    .find(|a| a.name() == "href")
                    .map(|a| a.value().trim_start_matches('#').to_string())
            })
        })
        .and_then(|id| images.get(&id).cloned());
    Ok(Flow {
        title: child_text(info, "book-title"),
        author: author.unwrap_or_default(),
        description: child_text(info, "annotation"),
        cover,
        toc: headings(&chapters),
        chapters,
        resources: Resources::Mem(images),
    })
}

fn fb2_block(node: roxmltree::Node, depth: usize, indent: u8, quote: bool, out: &mut Chapter) {
    if node.ancestors().take(130).count() > 128 {
        out.blocks.push(Block {
            k: "p",
            s: vec![Span {
                t: node
                    .descendants()
                    .filter(|n| n.is_text())
                    .filter_map(|n| n.text())
                    .collect(),
                ..Default::default()
            }],
            ..Default::default()
        });
        return;
    }
    if let Some(id) = node.attribute("id") {
        out.anchors
            .entry(id.to_string())
            .or_insert(out.blocks.len());
    }
    let paragraph = |kind: &'static str, flags: u8, out: &mut Chapter| {
        let mut spans = vec![];
        fb2_inline(node, flags, None, &mut spans);
        if spans.iter().any(|s: &Span| !s.t.trim().is_empty()) {
            out.blocks.push(Block {
                k: kind,
                s: spans,
                indent,
                q: quote,
                src: None,
            });
        }
    };
    match node.tag_name().name() {
        "p" => paragraph("p", 0, out),
        "v" => paragraph("p", 0, out),
        "subtitle" => paragraph("h4", 0, out),
        "text-author" => paragraph("p", html::ITALIC, out),
        "title" => {
            let lines: Vec<String> = node
                .children()
                .filter(|n| n.is_element())
                .map(|p| {
                    p.descendants()
                        .filter(|t| t.is_text())
                        .filter_map(|t| t.text())
                        .collect::<String>()
                        .trim()
                        .to_string()
                })
                .filter(|l| !l.is_empty())
                .collect();
            let kind = ["h1", "h1", "h1", "h2", "h3", "h4"][depth.min(5)];
            if !lines.is_empty() {
                out.blocks.push(Block {
                    k: kind,
                    s: vec![Span {
                        t: lines.join("\n"),
                        ..Default::default()
                    }],
                    ..Default::default()
                });
            }
        }
        "image" => {
            if let Some(href) = node.attributes().find(|a| a.name() == "href") {
                out.blocks.push(Block {
                    k: "img",
                    src: Some(href.value().trim_start_matches('#').to_string()),
                    ..Default::default()
                });
            }
        }
        name => {
            let inner = matches!(name, "epigraph" | "cite" | "poem");
            for child in node.children().filter(|n| n.is_element()) {
                let deeper = depth + (name == "section") as usize;
                fb2_block(child, deeper, indent + inner as u8, quote || inner, out);
            }
        }
    }
}

fn fb2_inline(node: roxmltree::Node, flags: u8, href: Option<&str>, out: &mut Vec<Span>) {
    if node.ancestors().take(130).count() > 128 {
        out.push(Span {
            t: node
                .descendants()
                .filter(|n| n.is_text())
                .filter_map(|n| n.text())
                .collect(),
            f: flags,
            a: href.map(str::to_string),
        });
        return;
    }
    for child in node.children() {
        if let Some(text) = child.text().filter(|_| child.is_text()) {
            let text = text.replace(['\n', '\r', '\t'], " ");
            match out.last_mut() {
                Some(s) if s.f == flags && s.a.as_deref() == href => s.t.push_str(&text),
                _ => out.push(Span {
                    t: text,
                    f: flags,
                    a: href.map(str::to_string),
                }),
            }
            continue;
        }
        let flag = match child.tag_name().name() {
            "strong" => html::BOLD,
            "emphasis" => html::ITALIC,
            "code" => html::CODE,
            "sup" => html::SUP,
            "sub" => html::SUB,
            "strikethrough" => html::STRIKE,
            _ => 0,
        };
        let link = child
            .attributes()
            .find(|a| a.name() == "href")
            .map(|a| a.value());
        let link = link.map(|l| {
            if external(l) {
                l.to_string()
            } else {
                format!("#~{}", l.trim_start_matches('#'))
            }
        });
        fb2_inline(child, flags | flag, link.as_deref().or(href), out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_paths() {
        assert_eq!(
            join("OEBPS/text/ch1.xhtml", "../img/a%20b.png#x"),
            ("OEBPS/img/a b.png".into(), "x".into())
        );
        assert_eq!(join("ch1.xhtml", "../../etc/passwd").0, "etc/passwd");
        assert_eq!(
            join("a/ch1.xhtml", "#note"),
            ("a/ch1.xhtml".into(), "note".into())
        );
    }

    #[test]
    fn splits_at_headings() {
        let html = "<h1>One</h1><p id=a>first</p><h1>Two</h1><p>second <a href='#a'>back</a></p>";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.html");
        std::fs::write(&path, html).unwrap();
        let flow = load(&path).unwrap();
        assert_eq!(flow.chapters.len(), 2);
        assert_eq!(
            flow.toc
                .iter()
                .map(|t| (t.t.as_str(), t.c))
                .collect::<Vec<_>>(),
            [("One", 0), ("Two", 1)]
        );
        assert_eq!(flow.chapters[1].blocks[1].s[1].a.as_deref(), Some("#0:a"));
        assert_eq!(flow.title, "book");
    }

    #[test]
    fn reads_fb2() {
        let fb2 = r##"<?xml version="1.0" encoding="windows-1251"?>
<FictionBook xmlns:l="http://www.w3.org/1999/xlink"><description><title-info>
<author><first-name>Ann</first-name><last-name>Author</last-name></author><book-title>The Book</book-title>
</title-info></description><body><section><title><p>Part</p></title><p>Hello <strong>bold</strong> <a l:href="#n1">note</a></p>
<epigraph><p>Quote</p></epigraph></section><section id="n1"><p>Note text</p></section></body>
<binary id="c.png" content-type="image/png">aGk=</binary></FictionBook>"##;
        let flow = super::fb2(fb2.as_bytes()).unwrap();
        assert_eq!(
            (flow.title.as_str(), flow.author.as_str()),
            ("The Book", "Ann Author")
        );
        assert_eq!(flow.chapters.len(), 2);
        assert_eq!(flow.chapters[0].blocks[0].k, "h1");
        assert_eq!(flow.chapters[0].blocks[1].s[3].a.as_deref(), Some("#1:n1"));
        assert!(flow.chapters[0].blocks[2].q);
        assert_eq!(flow.resource("c.png").unwrap(), b"hi");
    }
}
