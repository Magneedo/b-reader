//! The page engine: PDF, XPS, fixed-layout EPUB and anything else MuPDF
//! opens. MuPDF documents belong to the thread that opened them, so one
//! thread owns them all and other threads send it work. Nothing outside
//! this file names MuPDF, so the engine can be swapped (it is AGPL).

use std::path::Path;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result, bail};
use mupdf::{Colorspace, Document, Matrix, MetadataName, Outline, TextPageFlags};
use serde_json::{Value, json};

use crate::Reply;

type Docs = Vec<Option<Document>>;
type Job = Box<dyn FnOnce(&mut Docs) + Send>;

fn engine<T: Send + 'static>(
    work: impl FnOnce(&mut Docs) -> Result<T> + Send + 'static,
) -> Result<T> {
    static QUEUE: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        // A large stack: MuPDF and its Rust wrapper walk some structures
        // (outlines) recursively. It is reserved, not used, until needed.
        std::thread::Builder::new()
            .name("pages".into())
            .stack_size(64 << 20)
            .spawn(move || {
                let mut docs = Docs::new();
                for job in rx {
                    job(&mut docs);
                }
            })
            .expect("page engine thread");
        Mutex::new(tx)
    });
    let (tx, rx) = channel();
    let job: Job = Box::new(move |docs| {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(docs)))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("page operation failed")));
        let _ = tx.send(result);
    });
    queue
        .lock()
        .unwrap()
        .send(job)
        .ok()
        .context("page engine stopped")?;
    rx.recv().context("page engine stopped")?
}

fn doc(docs: &Docs, h: i64) -> Result<&Document> {
    docs.get(h as usize)
        .and_then(Option::as_ref)
        .context("document is closed")
}

fn load(path: &Path) -> Result<Document> {
    let mut doc = Document::open(path.to_str().context("bad path")?)?;
    if doc.needs_password()? {
        bail!("this document needs a password");
    }
    if doc.is_reflowable()? {
        doc.layout(480.0, 680.0, 13.0)?;
    }
    Ok(doc)
}

/// Outlines deeper than this are left out: the wrapper converts them
/// recursively, and a hostile file nests thousands of levels.
const MAX_OUTLINE_DEPTH: usize = 64;
const MAX_OUTLINE_ITEMS: usize = 100_000;

/// Whether a PDF's outline is too deep or too large to load, found by an
/// iterative walk of the outline objects themselves.
fn outline_too_big(path: &Path) -> bool {
    if crate::book::extension(path) != "pdf" {
        return false;
    }
    let walk = || -> Result<bool> {
        let pdf = mupdf::pdf::PdfDocument::open(path.to_str().context("bad path")?)?;
        let Some(outlines) = pdf.catalog()?.get_dict("Outlines")? else {
            return Ok(false);
        };
        let mut stack = vec![(outlines.get_dict("First")?, 1)];
        let mut seen = std::collections::HashSet::new();
        let mut items = 0;
        while let Some((node, depth)) = stack.pop() {
            let Some(node) = node else { continue };
            if node.is_indirect()? && !seen.insert(node.as_indirect()?) {
                continue;
            }
            items += 1;
            if depth > MAX_OUTLINE_DEPTH || items > MAX_OUTLINE_ITEMS {
                return Ok(true);
            }
            stack.push((node.get_dict("Next")?, depth));
            stack.push((node.get_dict("First")?, depth + 1));
        }
        Ok(false)
    };
    walk().unwrap_or(true)
}

fn flatten(outline: &[Outline], depth: usize, out: &mut Vec<Value>) {
    for item in outline {
        if let Some(dest) = &item.dest {
            out.push(json!({ "t": item.title, "p": dest.loc.page_number, "d": depth }));
        }
        flatten(&item.down, depth + 1, out);
    }
}

pub fn open(path: &Path) -> Result<Value> {
    let path = path.to_path_buf();
    engine(move |docs| {
        let doc = load(&path)?;
        let mut sizes = vec![];
        for i in 0..doc.page_count()? {
            let b = doc.load_page(i)?.bounds()?;
            sizes.push([b.x1 - b.x0, b.y1 - b.y0]);
        }
        if sizes.is_empty() {
            bail!("the document has no pages");
        }
        let mut outline = vec![];
        if !outline_too_big(&path) {
            flatten(&doc.outlines().unwrap_or_default(), 0, &mut outline);
        }
        let info = json!({
            "engine": "pages", "h": docs.len(), "sizes": sizes, "toc": outline,
            "title": doc.metadata(MetadataName::Title).unwrap_or_default(),
            "author": doc.metadata(MetadataName::Author).unwrap_or_default(),
        });
        docs.push(Some(doc));
        Ok(info)
    })
}

pub fn close(h: i64) -> Result<Value> {
    engine(move |docs| {
        if let Some(slot) = docs.get_mut(h as usize) {
            *slot = None;
        }
        Ok(json!({}))
    })
}

/// Title, author and, when the first page draws, a PNG of it for the library.
pub fn describe(path: &Path) -> Result<(String, String, Option<Vec<u8>>)> {
    let path = path.to_path_buf();
    engine(move |_| {
        let doc = load(&path)?;
        let cover = (|| -> Result<Vec<u8>> {
            let page = doc.load_page(0)?;
            let b = page.bounds()?;
            let (w, h) = (b.x1 - b.x0, b.y1 - b.y0);
            if !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0) {
                bail!("the first page has no size");
            }
            // Within 400 × 600 pixels, whatever the page's shape.
            let scale = (400.0 / w).min(600.0 / h);
            let pixmap = page.to_pixmap(
                &Matrix::new_scale(scale, scale),
                &Colorspace::device_rgb(),
                false,
                true,
            )?;
            let mut png = vec![];
            pixmap.write_to(&mut png, mupdf::ImageFormat::PNG)?;
            Ok(png)
        })();
        Ok((
            doc.metadata(MetadataName::Title).unwrap_or_default(),
            doc.metadata(MetadataName::Author).unwrap_or_default(),
            cover.ok(),
        ))
    })
}

/// One page as RGBA: width and height (u32 little-endian), then the pixels.
/// `scale` is pixels per point. `paper` and `ink` (0xRRGGBB) recolor white and black.
pub fn render(a: &Value) -> Result<Reply> {
    let (h, page) = (crate::int(a, "h")?, crate::int(a, "page")? as i32);
    let scale = a["scale"].as_f64().unwrap_or(1.0) as f32;
    let colors = a["paper"].as_i64().zip(a["ink"].as_i64());
    engine(move |docs| {
        let page = doc(docs, h)?.load_page(page)?;
        let b = page.bounds()?;
        // Never more than 16 megapixels, however far the reader zooms.
        let scale = scale.min((16e6 / ((b.x1 - b.x0) * (b.y1 - b.y0)).max(1.0)).sqrt());
        let mut pixmap = page.to_pixmap(
            &Matrix::new_scale(scale, scale),
            &Colorspace::device_rgb(),
            false,
            true,
        )?;
        if let Some((paper, ink)) = colors {
            pixmap.tint(ink as i32, paper as i32)?;
        }
        let (w, height, n, stride) = (
            pixmap.width() as usize,
            pixmap.height() as usize,
            pixmap.n() as usize,
            pixmap.stride() as usize,
        );
        let samples = pixmap.samples();
        let mut out = Vec::with_capacity(8 + w * height * 4 + 1);
        out.extend((w as u32).to_le_bytes());
        out.extend((height as u32).to_le_bytes());
        for row in samples.chunks(stride).take(height) {
            for px in row[..w * n].chunks(n) {
                out.extend([px[0], px[1], px[2], 255]);
            }
        }
        Ok(Reply::Bytes(out))
    })
}

fn rect(q: &mupdf::Quad) -> [f32; 4] {
    [
        q.ul.x.min(q.ll.x),
        q.ul.y.min(q.ur.y),
        q.ur.x.max(q.lr.x),
        q.ll.y.max(q.lr.y),
    ]
}

/// The page's text lines for selection (`x` holds each character's left
/// edge, then the last one's right edge) and its links.
pub fn text(h: i64, page: i32) -> Result<Value> {
    engine(move |docs| {
        let page = doc(docs, h)?.load_page(page)?;
        let text = page.to_text_page(TextPageFlags::empty())?;
        let mut lines = vec![];
        for block in text.blocks() {
            for line in block.lines() {
                let (mut t, mut x, mut end) = (String::new(), vec![], 0.0);
                for c in line.chars() {
                    let Some(ch) = c.char() else { continue };
                    let r = rect(&c.quad());
                    t.push(ch);
                    x.push(r[0]);
                    end = r[2];
                }
                if !t.trim().is_empty() {
                    x.push(end);
                    let b = line.bounds();
                    lines.push(json!({ "r": [b.x0, b.y0, b.x1, b.y1], "t": t, "x": x }));
                }
            }
        }
        let links: Vec<Value> = page
            .links()?
            .map(|l| json!({ "r": [l.bounds.x0, l.bounds.y0, l.bounds.x1, l.bounds.y1], "p": l.dest.map(|d| d.loc.page_number), "u": l.uri }))
            .collect();
        Ok(json!({ "lines": lines, "links": links }))
    })
}

/// Searches `count` pages from `from`; `next` is where to continue, if anywhere.
pub fn search(a: &Value) -> Result<Value> {
    let (h, from, count) = (
        crate::int(a, "h")?,
        crate::int(a, "from")? as i32,
        a["count"].as_i64().unwrap_or(20) as i32,
    );
    let q = crate::text(a, "q")?.to_string();
    engine(move |docs| {
        let doc = doc(docs, h)?;
        let pages = doc.page_count()?;
        let end = (from + count).min(pages);
        let mut hits = vec![];
        for p in from..end {
            for quad in doc.load_page(p)?.search(&q, 200)?.iter() {
                hits.push(json!({ "p": p, "r": rect(quad) }));
            }
        }
        Ok(json!({ "hits": hits, "next": (end < pages).then_some(end) }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_a_page() {
        // The smallest useful PDF: one page with the word Hello.
        let pdf = b"%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 100]/Contents 4 0 R/Resources<</Font<</F1 5 0 R>>>>>>endobj\n4 0 obj<</Length 44>>stream\nBT /F1 24 Tf 20 40 Td (Hello world) Tj ET\nendstream\nendobj\n5 0 obj<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>endobj\ntrailer<</Root 1 0 R>>\n";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.pdf");
        std::fs::write(&path, pdf).unwrap();
        let info = open(&path).unwrap();
        assert_eq!(info["sizes"], json!([[200.0, 100.0]]));
        let Reply::Bytes(px) = render(&json!({ "h": info["h"], "page": 0, "scale": 2.0 })).unwrap()
        else {
            panic!()
        };
        assert_eq!(px.len(), 8 + 400 * 200 * 4);
        assert!(px[8..].chunks(4).any(|p| p[0] < 128), "some ink");
        let t = text(info["h"].as_i64().unwrap(), 0).unwrap();
        assert_eq!(t["lines"][0]["t"], "Hello world");
        assert_eq!(t["lines"][0]["x"].as_array().unwrap().len(), 12);
        let found = search(&json!({ "h": info["h"], "from": 0, "q": "world" })).unwrap();
        assert_eq!(found["hits"].as_array().unwrap().len(), 1);
        assert_eq!(describe(&path).unwrap().2.unwrap()[1..4], *b"PNG");
        close(info["h"].as_i64().unwrap()).unwrap();
    }
}
