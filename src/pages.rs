//! The page engine: PDF, XPS and anything else MuPDF opens. MuPDF documents
//! belong to the thread that opened them, so one thread owns them all and
//! other threads send it work. Nothing outside this file names MuPDF, so the
//! engine can be swapped (it is AGPL).

use std::path::Path;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::ScopedJoinHandle;

use anyhow::{Context, Result, bail};
use mupdf::{
    CjkFontOrdering, Colorspace, Device, Document, Font, FontLoader, Matrix, MetadataName, Outline,
    Page, Pixmap, TextPageFlags,
};

use crate::book::{Book, Toc};
use crate::fixed::Fixed;
use crate::ui::{Fonts, Picture, find_font};

type Docs = Vec<Option<Box<dyn Paper>>>;
type Job = Box<dyn FnOnce(&mut Docs) + Send>;

/// Left, top, right, bottom in points.
pub type Rect = [f32; 4];

/// An open document; dropping it closes the file.
pub struct Doc {
    handle: usize,
    pub pages: usize,
    /// Size of the first page, a good guess for the others until `sizes`.
    pub first: [f32; 2],
}

impl Drop for Doc {
    fn drop(&mut self) {
        let handle = self.handle;
        send(move |docs| docs[handle] = None);
    }
}

pub struct Line {
    pub rect: Rect,
    pub text: String,
    /// Each character's left edge, then the last one's right edge.
    pub edges: Vec<f32>,
}

pub struct Link {
    pub rect: Rect,
    pub page: Option<usize>,
    pub url: String,
}

/// A file open on the page thread.
pub trait Paper {
    fn size(&mut self, page: usize) -> Result<[f32; 2]>;
    fn draw(&mut self, page: usize, look: Look) -> Result<Picture>;
    /// The page's text lines, for selection, and its links.
    fn text(&mut self, page: usize) -> Result<(Vec<Line>, Vec<Link>)>;
    /// Where `q` occurs on the pages from `from` to before `to`.
    fn search(&mut self, q: &str, from: usize, to: usize) -> Result<Vec<(usize, Rect)>>;
}

/// Finds the Chinese, Japanese and Korean fonts that PDFs name without
/// bringing them along.
struct SystemFonts;

impl FontLoader for SystemFonts {
    fn load_cjk_font(&self, _: &str, order: CjkFontOrdering, serif: bool) -> Option<Font> {
        let typical = match order {
            CjkFontOrdering::AdobeCns => '這',
            CjkFontOrdering::AdobeGb => '这',
            CjkFontOrdering::AdobeJapan => 'の',
            CjkFontOrdering::AdobeKorea => '한',
        };
        let family = if serif { "serif" } else { "sans-serif" };
        let font = |typical| {
            let (file, index) = find_font(family, false, false, Some(typical))?;
            Font::new_with_index(&file, index as i32).ok()
        };
        // MuPDF can't read the Chinese font of newer iPhones. The Japanese
        // one has most of its characters.
        font(typical).or_else(|| font('の'))
    }
}

/// Runs `job` on the page thread, after those sent before it.
fn send(job: impl FnOnce(&mut Docs) + Send + 'static) {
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
                mupdf::set_font_loader(SystemFonts);
                for job in rx {
                    let job = std::panic::AssertUnwindSafe(|| job(&mut docs));
                    let _ = std::panic::catch_unwind(job);
                }
            })
            .expect("page engine thread");
        Mutex::new(tx)
    });
    let queue = queue.lock().unwrap_or_else(|e| e.into_inner());
    let _ = queue.send(Box::new(job));
}

/// Runs `work` on the page thread and waits for its answer.
fn engine<T: Send + 'static>(
    work: impl FnOnce(&mut Docs) -> Result<T> + Send + 'static,
) -> Result<T> {
    let (tx, rx) = channel();
    send(move |docs| {
        let _ = tx.send(work(docs));
    });
    rx.recv().context("page operation failed")?
}

fn load(path: &Path) -> Result<Document> {
    let doc = Document::open(path.to_str().context("bad path")?)?;
    if doc.needs_password()? {
        bail!("this document needs a password");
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

fn flatten(outline: &[Outline], depth: usize, out: &mut Vec<Toc>) {
    for item in outline {
        if let Some(dest) = &item.dest {
            out.push(Toc {
                title: item.title.clone(),
                chapter: dest.loc.page_number as usize,
                block: 0,
                depth,
            });
        }
        flatten(&item.down, depth + 1, out);
    }
}

pub fn open(path: &Path) -> Result<Doc> {
    let path = path.to_path_buf();
    keep(move || {
        let doc = load(&path)?;
        Ok((doc.page_count()? as usize, Box::new(doc)))
    })
}

/// Opens a book whose files are its pages.
pub fn open_fixed(book: Arc<Book>) -> Result<Doc> {
    let pages = book.outline.files.len();
    let mut fonts = Fonts::default();
    let known = crate::db::setting("fonts").unwrap_or_default();
    fonts.known = serde_json::from_str(&known).unwrap_or_default();
    keep(move || Ok((pages, Box::new(Fixed::new(book, fonts)))))
}

/// Opens a file on the page thread and gives it a place there.
fn keep(open: impl FnOnce() -> Result<(usize, Box<dyn Paper>)> + Send + 'static) -> Result<Doc> {
    engine(move |docs| {
        let (pages, mut doc) = open()?;
        if pages == 0 {
            bail!("the document has no pages");
        }
        let first = doc.size(0)?;
        let handle = docs.iter().position(Option::is_none).unwrap_or(docs.len());
        if handle == docs.len() {
            docs.push(Some(doc));
        } else {
            docs[handle] = Some(doc);
        }
        Ok(Doc {
            handle,
            pages,
            first,
        })
    })
}

/// The contents of a document; its entries' chapters are pages.
pub fn outline(path: &Path) -> Result<Vec<Toc>> {
    let path = path.to_path_buf();
    engine(move |_| {
        let mut toc = vec![];
        if !outline_too_big(&path) {
            flatten(&load(&path)?.outlines().unwrap_or_default(), 0, &mut toc);
        }
        Ok(toc)
    })
}

/// Title, author and, when the first page draws, a PNG of it for the library.
pub fn describe(path: &Path) -> Result<(String, String, Option<Vec<u8>>)> {
    let path = path.to_path_buf();
    engine(move |_| {
        let doc = load(&path)?;
        if doc.page_count()? == 0 {
            bail!("the document has no pages");
        }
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

/// How to draw one page.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Look {
    /// Width and height in pixels.
    pub size: (usize, usize),
    /// What white and black become (0xRRGGBB).
    pub colors: Option<(u32, u32)>,
}

/// Draws a page in strips, each on its own core.
fn paint(page: &Page, look: Look) -> Result<Picture> {
    let (width, height) = look.size;
    let b = page.bounds()?;
    let x = width as f32 / (b.x1 - b.x0);
    let y = height as f32 / (b.y1 - b.y0);
    let matrix = Matrix::new(x, 0.0, 0.0, y, -b.x0 * x, -b.y0 * y);
    let list = page.to_display_list(true)?;
    let strip = &|top: usize, pixels: &mut [u32]| -> Result<()> {
        let (w, h, top) = (width as i32, (pixels.len() / width) as i32, top as i32);
        let mut map = Pixmap::new(&Colorspace::device_rgb(), 0, top, w, h, false)?;
        map.clear_with(255)?;
        let area = mupdf::Rect::new(0.0, top as f32, w as f32, (top + h) as f32);
        list.run(&Device::from_pixmap(&map)?, &matrix, area)?;
        if let Some((paper, ink)) = look.colors {
            map.tint(ink as i32, paper as i32)?;
        }
        let (n, stride) = (map.n() as usize, map.stride() as usize);
        let rows = map.samples().chunks(stride);
        for (to, row) in pixels.chunks_mut(width).zip(rows) {
            for (to, p) in to.iter_mut().zip(row.chunks_exact(n)) {
                *to = u32::from_be_bytes([0, p[0], p[1], p[2]]);
            }
        }
        Ok(())
    };
    let mut pixels = vec![0; width * height];
    let rows = height.div_ceil(4).max(1);
    let strips = pixels.chunks_mut(rows * width).enumerate();
    std::thread::scope(|s| {
        let run = |(i, pixels)| s.spawn(move || strip(i * rows, pixels));
        let strips: Vec<_> = strips.map(run).collect();
        let done = |s: ScopedJoinHandle<Result<()>>| s.join().unwrap_or(Ok(()));
        strips.into_iter().try_for_each(done)
    })?;
    Ok(Picture {
        width,
        height,
        pixels,
        opaque: true,
    })
}

impl Paper for Document {
    fn size(&mut self, page: usize) -> Result<[f32; 2]> {
        let b = self.load_page(page as i32)?.bounds()?;
        Ok([b.x1 - b.x0, b.y1 - b.y0])
    }

    fn draw(&mut self, page: usize, look: Look) -> Result<Picture> {
        paint(&self.load_page(page as i32)?, look)
    }

    fn text(&mut self, page: usize) -> Result<(Vec<Line>, Vec<Link>)> {
        let page = self.load_page(page as i32)?;
        let text = page.to_text_page(TextPageFlags::empty())?;
        let mut lines = vec![];
        for block in text.blocks() {
            for line in block.lines() {
                let (mut text, mut edges, mut end) = (String::new(), vec![], 0.0);
                for c in line.chars() {
                    let Some(ch) = c.char() else { continue };
                    let r = rect(&c.quad());
                    text.push(ch);
                    edges.push(r[0]);
                    end = r[2];
                }
                if !text.trim().is_empty() {
                    edges.push(end);
                    let b = line.bounds();
                    let rect = [b.x0, b.y0, b.x1, b.y1];
                    lines.push(Line { rect, text, edges });
                }
            }
        }
        let links = page.links()?.map(|l| Link {
            rect: [l.bounds.x0, l.bounds.y0, l.bounds.x1, l.bounds.y1],
            page: l.dest.map(|d| d.loc.page_number as usize),
            url: l.uri,
        });
        Ok((lines, links.collect()))
    }

    fn search(&mut self, q: &str, from: usize, to: usize) -> Result<Vec<(usize, Rect)>> {
        // This thread reads the pages, each is searched on its own core.
        std::thread::scope(|s| {
            let find = |p| {
                let page = self.load_page(p as i32)?.to_display_list(true)?;
                Ok((p, s.spawn(move || page.search(q, 200))))
            };
            let pages: Vec<_> = (from..to).map(find).collect::<Result<_>>()?;
            let mut hits = vec![];
            for (p, found) in pages {
                let found = found.join().ok().context("search failed")??;
                hits.extend(found.iter().map(|quad| (p, rect(quad))));
            }
            Ok(hits)
        })
    }
}

impl Doc {
    fn ask<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut dyn Paper) -> Result<T> + Send + 'static,
        done: impl FnOnce(Result<T>) + Send + 'static,
    ) {
        let handle = self.handle;
        send(move |docs| {
            let doc = docs.get_mut(handle).and_then(Option::as_mut);
            done(
                doc.context("document is closed")
                    .and_then(|doc| work(&mut **doc)),
            );
        });
    }

    /// Sizes of the pages from `from` on, up to `count`.
    pub fn sizes(
        &self,
        from: usize,
        count: usize,
        done: impl FnOnce(Result<Vec<[f32; 2]>>) + Send + 'static,
    ) {
        let end = (from + count).min(self.pages);
        self.ask(move |doc| (from..end).map(|p| doc.size(p)).collect(), done);
    }

    pub fn render(
        &self,
        page: usize,
        look: Look,
        done: impl FnOnce(Result<Picture>) + Send + 'static,
    ) {
        self.ask(move |doc| doc.draw(page, look), done);
    }

    pub fn text(
        &self,
        page: usize,
        done: impl FnOnce(Result<(Vec<Line>, Vec<Link>)>) + Send + 'static,
    ) {
        self.ask(move |doc| doc.text(page), done);
    }

    /// Where `q` occurs on `count` pages from `from`: page and place.
    pub fn search(
        &self,
        q: &str,
        from: usize,
        count: usize,
        done: impl FnOnce(Result<Vec<(usize, Rect)>>) + Send + 'static,
    ) {
        let (q, end) = (q.to_string(), (from + count).min(self.pages));
        self.ask(move |doc| doc.search(&q, from, end), done);
    }
}

fn rect(q: &mupdf::Quad) -> [f32; 4] {
    [
        q.ul.x.min(q.ll.x),
        q.ul.y.min(q.ur.y),
        q.ur.x.max(q.lr.x),
        q.ll.y.max(q.lr.y),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_a_page() {
        // The smallest useful PDF: one page with the word Hello.
        let pdf = b"%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 100]/Contents 4 0 R/Resources<</Font<</F1 5 0 R>>>>>>endobj\n4 0 obj<</Length 44>>stream\nBT /F1 24 Tf 20 40 Td (Hello world) Tj ET\nendstream\nendobj\n5 0 obj<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>endobj\ntrailer<</Root 1 0 R>>\n";
        let path = std::env::temp_dir().join(format!("brenreader-{}.pdf", std::process::id()));
        std::fs::write(&path, pdf).unwrap();
        let doc = open(&path).unwrap();
        assert_eq!((doc.pages, doc.first), (1, [200.0, 100.0]));
        let (tx, rx) = channel();
        let look = Look {
            size: (400, 200),
            colors: None,
        };
        let to = tx.clone();
        doc.render(0, look, move |image| {
            let image = image.unwrap();
            assert_eq!((image.width, image.height), (400, 200));
            let ink = image.pixels.iter().any(|p| p & 0xff < 128);
            to.send(ink).unwrap();
        });
        assert!(rx.recv().unwrap(), "some ink");
        let to = tx.clone();
        doc.text(0, move |text| {
            let line = &text.unwrap().0[0];
            to.send(line.text == "Hello world" && line.edges.len() == 12)
                .unwrap();
        });
        assert!(rx.recv().unwrap());
        doc.search("world", 0, 5, move |hits| {
            tx.send(hits.unwrap().len() == 1).unwrap()
        });
        assert!(rx.recv().unwrap());
        assert_eq!(describe(&path).unwrap().2.unwrap()[1..4], *b"PNG");
        std::fs::remove_file(path).unwrap();
    }
}
