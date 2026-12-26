//! Pictures: decoded and scaled to the size they are shown at.

use anyhow::{Context, Result, bail};
use mupdf::{ColorParams, Colorspace, Device, Image, Matrix, Pixmap};

use crate::ui::Picture;

/// How a picture fits the box it is for.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Fit {
    /// Fills it; what sticks out is cut off.
    Cover(usize, usize),
    /// Fits inside, and is not made larger than it is.
    Within(usize, usize),
    /// Fits inside, and is made larger for that.
    #[cfg(feature = "kobo")]
    Inside(usize, usize),
    Exact(usize, usize),
}

/// A picture of 0xAARRGGBB pixels, the alpha not multiplied in.
struct Raw {
    width: usize,
    height: usize,
    pixels: Vec<u32>,
}

/// The size to decode to, and the part of it that is kept.
fn target((w, h): (usize, usize), fit: Fit) -> (usize, usize, usize, usize) {
    let (fw, fh) = (w as f64, h as f64);
    match fit {
        Fit::Cover(to_w, to_h) => {
            let scale = (to_w as f64 / fw).max(to_h as f64 / fh);
            let grown = |v: f64, least: usize| ((v * scale).round() as usize).max(least);
            (grown(fw, to_w), grown(fh, to_h), to_w, to_h)
        }
        Fit::Exact(w, h) => (w, h, w, h),
        Fit::Within(to_w, to_h) => {
            let scale = (to_w as f64 / fw).min(to_h as f64 / fh).min(1.0);
            let w = ((fw * scale).round() as usize).max(1);
            let h = ((fh * scale).round() as usize).max(1);
            (w, h, w, h)
        }
        #[cfg(feature = "kobo")]
        Fit::Inside(to_w, to_h) => {
            let scale = (to_w as f64 / fw).min(to_h as f64 / fh);
            let size = |v: f64, most: usize| ((v * scale).round() as usize).clamp(1, most);
            let (w, h) = (size(fw, to_w), size(fh, to_h));
            (w, h, w, h)
        }
    }
}

/// Everything MuPDF knows (JPEG, PNG, GIF, BMP, TIFF, JPEG 2000 and more),
/// WebP and Windows icons.
fn open(bytes: &[u8]) -> Result<Image> {
    let raw = if is_webp(bytes) {
        webp(bytes)?
    } else {
        match ico(bytes) {
            Some(Icon::Pixels(raw)) => raw,
            Some(Icon::Png(png)) => return Ok(Image::from_bytes(png)?),
            None => return Ok(Image::from_bytes(bytes)?),
        }
    };
    let (w, h) = (raw.width as i32, raw.height as i32);
    let mut map = Pixmap::new_with_w_h(&Colorspace::device_rgb(), w, h, true)?;
    let to = map.samples_mut().as_chunks_mut::<4>().0;
    for (to, p) in to.iter_mut().zip(raw.pixels) {
        let [a, r, g, b] = p.to_be_bytes();
        // MuPDF wants the alpha multiplied in.
        let part = |v: u8| (v as u32 * a as u32 / 255) as u8;
        *to = [part(r), part(g), part(b), a];
    }
    Ok(Image::from_pixmap(&map)?)
}

fn is_webp(bytes: &[u8]) -> bool {
    bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP")
}

/// Width and height of a picture, found without decoding all of it.
pub fn size(bytes: &[u8]) -> Result<(usize, usize)> {
    let (w, h) = if is_webp(bytes) {
        image_webp::WebPDecoder::new(std::io::Cursor::new(bytes))?.dimensions()
    } else {
        let image = open(bytes)?;
        (image.width(), image.height())
    };
    if w == 0 || h == 0 {
        bail!("an empty picture");
    }
    let (w, h) = (w as usize, h as usize);
    Ok(if orientation(bytes) >= 5 {
        (h, w)
    } else {
        (w, h)
    })
}

/// Reads a picture; a JPEG at a fraction of its size when that is enough.
pub fn decode(bytes: &[u8], fit: Fit) -> Result<Picture> {
    let image = open(bytes)?;
    let turn = orientation(bytes);
    let (w, h) = (image.width() as usize, image.height() as usize);
    if w == 0 || h == 0 {
        bail!("an empty picture");
    }
    let turned = if turn >= 5 { (h, w) } else { (w, h) };
    let (to_w, to_h, keep_w, keep_h) = target(turned, fit);
    if to_w.max(to_h) > 16_000 {
        bail!("a picture too long to show");
    }
    let alpha = !bytes.starts_with(&[0xff, 0xd8]);
    let mut pixmap =
        Pixmap::new_with_w_h(&Colorspace::device_rgb(), to_w as i32, to_h as i32, alpha)?;
    pixmap.clear()?;
    let (w, h) = (to_w as f32, to_h as f32);
    let matrix = match turn {
        3 => Matrix::new(-w, 0.0, 0.0, -h, w, h),
        6 => Matrix::new(0.0, h, -w, 0.0, w, 0.0),
        8 => Matrix::new(0.0, -h, w, 0.0, 0.0, h),
        _ => Matrix::new(w, 0.0, 0.0, h, 0.0, 0.0),
    };
    let device = Device::from_pixmap(&pixmap)?;
    device.fill_image(&image, &matrix, 1.0, ColorParams::default())?;
    drop(device);
    let (n, stride) = (pixmap.n() as usize, pixmap.stride() as usize);
    let mut pixels = Vec::with_capacity(keep_w * keep_h);
    let mut opaque = true;
    // Convert only the middle of a cover, without a second pixel buffer.
    let left = (to_w - keep_w) / 2 * n;
    let top = (to_h - keep_h) / 2;
    for row in pixmap.samples().chunks_exact(stride).skip(top).take(keep_h) {
        for p in row[left..left + keep_w * n].chunks_exact(n) {
            let a = if n == 4 { p[3] } else { 255 };
            opaque &= a == 255;
            // MuPDF's colors have the alpha multiplied in.
            let part = |v: u8| match a {
                0 | 255 => v as u32,
                _ => (v as u32 * 255 / a as u32).min(255),
            };
            pixels.push((a as u32) << 24 | part(p[0]) << 16 | part(p[1]) << 8 | part(p[2]));
        }
    }
    Ok(Picture {
        width: keep_w,
        height: keep_h,
        pixels,
        opaque,
    })
}

fn webp(bytes: &[u8]) -> Result<Raw> {
    let mut decoder = image_webp::WebPDecoder::new(std::io::Cursor::new(bytes))?;
    let (width, height) = decoder.dimensions();
    let (width, height) = (width as usize, height as usize);
    if width * height > 64 << 20 {
        bail!("a picture too large to show");
    }
    let n = if decoder.has_alpha() { 4 } else { 3 };
    let mut data = vec![0; decoder.output_buffer_size().context("too large")?];
    decoder.read_image(&mut data)?;
    let pixels = data.chunks_exact(n).map(|p| {
        let a = if n == 4 { p[3] } else { 255 };
        u32::from_be_bytes([a, p[0], p[1], p[2]])
    });
    Ok(Raw {
        width,
        height,
        pixels: pixels.collect(),
    })
}

enum Icon<'a> {
    Pixels(Raw),
    Png(&'a [u8]),
}

/// The largest picture of a Windows icon.
fn ico(bytes: &[u8]) -> Option<Icon<'_>> {
    let short =
        |at: usize| Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?) as usize);
    let long =
        |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize);
    if short(0)? != 0 || short(2)? != 1 {
        return None;
    }
    let side = |v: u8| if v == 0 { 256 } else { v as usize };
    let entries = (0..short(4)?).map(|i| 6 + i * 16);
    let best = entries.max_by_key(|&e| {
        let size = bytes.get(e).map_or(0, |&w| side(w));
        (size, short(e + 6).unwrap_or(0))
    })?;
    let at = long(best + 12)?;
    let data = bytes.get(at..)?;
    if data.starts_with(b"\x89PNG") {
        return Some(Icon::Png(data));
    }
    // A bitmap without its file header, twice as tall for the mask below it.
    let (width, height) = (long(at + 4)?, long(at + 8)? / 2);
    let bits = short(at + 14)?;
    if width == 0 || height == 0 || width > 1024 || height > 1024 {
        return None;
    }
    let colors = if bits <= 8 {
        long(at + 32)?.min(256)
    } else {
        0
    };
    let colors = if bits <= 8 && colors == 0 {
        1 << bits
    } else {
        colors
    };
    let table = at + long(at)?;
    let start = table + colors * 4;
    let stride = (width * bits).div_ceil(32) * 4;
    let mask = start + stride * height;
    let mask_stride = width.div_ceil(32) * 4;
    let mut pixels = Vec::with_capacity(width * height);
    for y in (0..height).rev() {
        for x in 0..width {
            let row = start + y * stride;
            let color = |at: usize| Some(long(at)? as u32 & 0xffffff);
            let p = match bits {
                32 => long(row + x * 4)? as u32,
                24 => {
                    let p = bytes.get(row + x * 3..row + x * 3 + 3)?;
                    u32::from_be_bytes([0, p[2], p[1], p[0]])
                }
                1 | 4 | 8 => {
                    let byte = *bytes.get(row + x * bits / 8)? as usize;
                    let shift = 8 - bits - x * bits % 8;
                    color(table + (byte >> shift & ((1 << bits) - 1)) * 4)?
                }
                _ => return None,
            };
            let hidden = bytes.get(mask + y * mask_stride + x / 8);
            let hidden = hidden.is_some_and(|m| m >> (7 - x % 8) & 1 == 1);
            pixels.push(match bits {
                32 => p,
                _ if hidden => 0,
                _ => p | 0xff000000,
            });
        }
    }
    // Old icons have 32 bits but only use the mask.
    if bits == 32 && pixels.iter().all(|p| p >> 24 == 0) {
        pixels.iter_mut().for_each(|p| *p |= 0xff000000);
    }
    Some(Icon::Pixels(Raw {
        width,
        height,
        pixels,
    }))
}

/// How a photo was held, from its Exif data: 1 upright, 3, 6 or 8 turned.
fn orientation(bytes: &[u8]) -> u16 {
    let find = || {
        let head = &bytes[..bytes.len().min(64 << 10)];
        if !head.starts_with(&[0xff, 0xd8]) {
            return None;
        }
        let at = head.windows(6).position(|w| w == b"Exif\0\0")? + 6;
        let tiff = &head[at..];
        let little = tiff.starts_with(b"II");
        let number = |at: usize, len: usize| {
            let part = tiff.get(at..at + len)?;
            let add = |n: usize, b: &u8| n << 8 | *b as usize;
            Some(match little {
                true => part.iter().rev().fold(0, add),
                false => part.iter().fold(0, add),
            })
        };
        let table = number(4, 4)?;
        let mut entries = (0..number(table, 2)?).map(|i| table + 2 + i * 12);
        let entry = entries.find(|&e| number(e, 2) == Some(0x112))?;
        number(entry + 8, 2)
    };
    match find() {
        Some(turn @ (3 | 6 | 8)) => turn as u16,
        _ => 1,
    }
}
