//! Comics for readers with a small screen: the pages as large as they are
//! shown there, so that there is less to load, to keep and to unpack.

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Mutex, PoisonError};

use anyhow::Result;

use super::comic::Comic;
use super::pictures::{Picture, is_jpeg};
use crate::http::{self, Res};
use crate::zip::Writer;

/// The screens we know, upright: any size somebody asks for would be a way to
/// keep the server busy.
const SCREENS: [(&str, usize, usize); 1] = [("1264x1680", 1264, 1680)];
/// Comics on their way at the same time: each holds a page or two in memory.
const MOST: usize = 2;
const QUALITY: u8 = 88;

/// One of those comics.
struct Place;

static TAKEN: AtomicUsize = AtomicUsize::new(0);

impl Place {
    fn take() -> Option<Place> {
        let place = Place;
        (TAKEN.fetch_add(1, SeqCst) < MOST).then_some(place)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        TAKEN.fetch_sub(1, SeqCst);
    }
}

/// A comic with its pages fitted to `screen`; None when it has to go as it is,
/// also when enough others are being made. It is sent while it is made: a long
/// one takes a minute.
pub fn comic(path: &Path, screen: &str) -> Option<Res> {
    let (_, width, height) = *SCREENS.iter().find(|s| s.0 == screen)?;
    let open = |file| Comic::open(file).ok().filter(|c| !c.pages.is_empty());
    let file = File::open(path).ok()?;
    open(file.try_clone().ok()?)?;
    let place = Place::take()?;
    let body = move |to: &mut dyn Write| {
        let _place = place;
        let comic = open(file).ok_or(io::ErrorKind::InvalidData)?;
        write(&comic, to, (width, height))
    };
    Some(Res::stream("application/x-cbz", Box::new(body)).with("Cache-Control", "no-cache"))
}

fn write(comic: &Comic, to: &mut dyn Write, screen: (usize, usize)) -> io::Result<()> {
    let mut out = Writer::new(to);
    // Which way it is read, and what its chapters are.
    if let Some(about) = comic.file("ComicInfo.xml") {
        out.add("ComicInfo.xml", &about, true)?;
    }
    for n in 0..comic.pages.len() {
        let page = {
            // Whoever else wants one waits here, with nothing in memory yet.
            static TURN: Mutex<()> = Mutex::new(());
            let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
            let page = comic.page(n).map_err(io::Error::other)?.unwrap_or_default().0;
            let made = http::thread_with(move || fitted(page, screen))?.join();
            made.map_err(|_| io::Error::other("a page went wrong"))?
        };
        out.add(&format!("{:04}.{}", n + 1, ending(&page)), &page, false)?;
    }
    out.finish()?.flush()
}

/// What readers go by.
fn ending(page: &[u8]) -> &'static str {
    match page {
        [0x89, b'P', ..] => "png",
        [b'R', b'I', ..] => "webp",
        [b'G', b'I', ..] => "gif",
        [b'B', b'M', ..] => "bmp",
        _ if is_jpeg(page) => "jpg",
        [0xff, 0x0a, ..] | [0, 0, 0, 12, ..] => "jxl",
        _ => "avif",
    }
}

/// A page as large as it is shown; as it was when that is no gain, or when it
/// is a kind of picture we cannot read.
fn fitted(page: Vec<u8>, (width, height): (usize, usize)) -> Vec<u8> {
    let made = || -> Result<Option<Vec<u8>>> {
        let whole = Picture::read(&page, None)?;
        let (w, h) = (whole.width, whole.height);
        // A double page is shown with the reader on its side.
        let (width, height) = if w > h { (height, width) } else { (width, height) };
        let small = match w * height > h * width {
            true => (width, (h * width + w / 2) / w),
            false => ((w * height + h / 2) / h, height),
        };
        if small.0 >= w || small.1 >= h {
            return Ok(None);
        }
        whole.sized(small.0.max(1), small.1.max(1)).jpeg(QUALITY).map(Some)
    };
    match made() {
        Ok(Some(small)) if small.len() < page.len() => small,
        _ => page,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::books::pictures::tests::plain;

    #[test]
    fn pages_fit_the_screen() {
        let size = |w, h, grey| {
            let page = plain(w, h, grey).jpeg(95).unwrap();
            let small = Picture::read(&fitted(page, (1264, 1680)), None).unwrap();
            (small.width, small.height)
        };
        assert_eq!(size(2000, 3000, true), (1120, 1680));
        assert_eq!(size(2000, 2200, false), (1264, 1390));
        assert_eq!(size(4000, 3000, false), (1680, 1260));
        assert_eq!(size(900, 1300, false), (900, 1300));
        assert_eq!(size(4, 16000, false), (1, 1680));
        assert_eq!(fitted(b"GIF89a".to_vec(), (1264, 1680)), b"GIF89a");
    }

    #[test]
    fn few_are_made_at_once() {
        let places: Vec<Place> = std::iter::from_fn(Place::take).collect();
        assert_eq!(places.len(), MOST);
        drop(places);
        assert!(Place::take().is_some());
    }

    #[test]
    fn a_comic_is_made_smaller() {
        let mut zip = Writer::new(http::temporary(&std::env::temp_dir()).unwrap());
        zip.add("ComicInfo.xml", b"<ComicInfo/>", true).unwrap();
        for name in ["p10.jpg", "p2.jpg", "p1.jpg"] {
            let page = plain(if name == "p2.jpg" { 1500 } else { 2000 }, 3000, true);
            zip.add(name, &page.jpeg(90).unwrap(), false).unwrap();
        }
        zip.add("p3.gif", b"GIF89a", false).unwrap();
        let comic = Comic::open(zip.finish().unwrap()).unwrap();
        let mut out = http::temporary(&std::env::temp_dir()).unwrap();
        write(&comic, &mut out, (1264, 1680)).unwrap();
        let small = Comic::open(out).unwrap();
        let widths: Vec<usize> = [0, 1, 3]
            .iter()
            .map(|n| Picture::read(&small.page(*n).unwrap().unwrap().0, None).unwrap().width)
            .collect();
        assert_eq!((small.pages.len(), widths), (4, vec![1120, 840, 1120]));
        assert_eq!(small.page(2).unwrap().unwrap(), (b"GIF89a".to_vec(), "image/gif"));
        assert_eq!(small.file("ComicInfo.xml").unwrap(), b"<ComicInfo/>");
    }
}
