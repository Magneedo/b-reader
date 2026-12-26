//! Pictures: covers from whatever people upload, and small copies of them.

use std::io::Cursor;

use anyhow::{Context, Result, bail};
use image_webp::WebPDecoder;
use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::{DecoderOptions, JpegScale};
use zune_png::PngDecoder;

/// Red, green and blue, row by row.
pub struct Picture {
    pub width: usize,
    pub height: usize,
    data: Vec<u8>,
}

/// Difference between the parts of a color that nobody sees.
const FAINT: u8 = 12;

/// More pixels than any cover has; each takes three bytes.
const MOST: usize = 40_000_000;

pub fn is_jpeg(data: &[u8]) -> bool {
    data.starts_with(&[0xff, 0xd8, 0xff])
}

/// Any picture as a JPEG for a cover; one that is a JPEG stays as it is.
pub fn as_jpeg(data: Vec<u8>) -> Result<Vec<u8>> {
    if is_jpeg(&data) {
        Picture::read(&data, Some(64))?;
        return Ok(data);
    }
    Picture::read(&data, None)?.jpeg(92)
}

impl Picture {
    /// Reads a JPEG, PNG, WebP or BMP. When only a small copy of `width` is
    /// wanted, a JPEG is not unpacked in full.
    pub fn read(data: &[u8], width: Option<usize>) -> Result<Picture> {
        let sane = |w: usize, h: usize| match w > 0 && h > 0 && w.max(h) < 1 << 16 && w * h <= MOST {
            true => Ok(()),
            false => bail!("the picture is too large"),
        };
        let from = Cursor::new(data);
        match data {
            _ if is_jpeg(data) => {
                let mut d = JpegDecoder::new(from.clone());
                d.decode_headers()?;
                let info = d.info().context("no picture")?;
                let (w, h) = (info.width as usize, info.height as usize);
                sane(w, h)?;
                let enough = |part: usize| width.is_some_and(|small| w / part >= 2 * small);
                let scale = [(8, JpegScale::Eighth), (4, JpegScale::Quarter), (2, JpegScale::Half)];
                let scale = scale.into_iter().find(|s| enough(s.0));
                let part = scale.map_or(1, |s| s.0);
                let how = DecoderOptions::default()
                    .set_max_width(w)
                    .set_max_height(h)
                    .jpeg_set_out_colorspace(ColorSpace::RGB)
                    .jpeg_set_scale(scale.map(|s| s.1));
                let data = JpegDecoder::new_with_options(from, how).decode()?;
                Picture::of(w.div_ceil(part), h.div_ceil(part), 3, &data)
            }
            [0x89, b'P', b'N', b'G', ..] => {
                let how = DecoderOptions::default()
                    .png_set_strip_to_8bit(true)
                    .inflate_set_limit(4 * MOST + (1 << 20));
                let mut d = PngDecoder::new_with_options(from, how);
                d.decode_headers()?;
                let (w, h) = d.dimensions().context("no picture")?;
                sane(w, h)?;
                let data = d.decode_raw()?;
                Picture::of(w, h, data.len() / (w * h), &data)
            }
            [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => {
                let mut d = WebPDecoder::new(from)?;
                let (w, h) = (d.dimensions().0 as usize, d.dimensions().1 as usize);
                sane(w, h)?;
                let parts = if d.has_alpha() { 4 } else { 3 };
                let mut data = vec![0; w * h * parts];
                d.read_image(&mut data)?;
                Picture::of(w, h, parts, &data)
            }
            [b'B', b'M', ..] => bitmap(data, sane),
            _ => bail!("not a JPEG, PNG, WebP or BMP"),
        }
    }

    /// From one (grey), two (grey, alpha), three or four values for each pixel.
    fn of(width: usize, height: usize, parts: usize, data: &[u8]) -> Result<Picture> {
        if data.len() < width * height * parts || !(1..=4).contains(&parts) {
            bail!("the picture is damaged");
        }
        let mut out = Vec::with_capacity(width * height * 3);
        for p in data[..width * height * parts].chunks_exact(parts) {
            // What is transparent becomes white.
            let on = |v: u8, a: u8| ((v as u32 * a as u32 + 255 * (255 - a as u32)) / 255) as u8;
            match *p {
                [g] => out.extend([g; 3]),
                [g, a] => out.extend([on(g, a); 3]),
                [r, g, b] => out.extend([r, g, b]),
                [r, g, b, a] => out.extend([on(r, a), on(g, a), on(b, a)]),
                _ => {}
            }
        }
        Ok(Picture { width, height, data: out })
    }

    /// A smaller copy of this width.
    pub fn scaled(self, width: usize) -> Picture {
        if width == 0 || width >= self.width {
            return self;
        }
        let height = (self.height * width / self.width).max(1);
        self.sized(width, height)
    }

    /// A copy no larger than the picture; every new pixel is the mean of those
    /// it covers.
    pub fn sized(self, width: usize, height: usize) -> Picture {
        let (w, h) = (self.width, self.height);
        let mut out = Vec::with_capacity(width * height * 3);
        let mut row = vec![0u32; width * 3];
        let mut sum = vec![0u64; width * 3];
        // Old rows are `height` high and new ones `h`, so that all is whole numbers.
        let mut free = h;
        for line in self.data.chunks_exact(w * 3) {
            row.fill(0);
            let (mut to, mut room) = (0, w);
            for pixel in line.as_chunks::<3>().0 {
                let mut left = width;
                while left > 0 {
                    let n = left.min(room);
                    for (sum, v) in row[to * 3..].iter_mut().zip(pixel) {
                        *sum += *v as u32 * n as u32;
                    }
                    left -= n;
                    room -= n;
                    if room == 0 && to + 1 < width {
                        (to, room) = (to + 1, w);
                    }
                }
            }
            let mut left = height;
            while left > 0 && out.len() < width * height * 3 {
                let n = left.min(free);
                for (sum, v) in sum.iter_mut().zip(&row) {
                    *sum += *v as u64 * n as u64;
                }
                left -= n;
                free -= n;
                if free == 0 {
                    let all = (w * h) as u64;
                    out.extend(sum.iter().map(|s| ((s + all / 2) / all) as u8));
                    sum.fill(0);
                    free = h;
                }
            }
        }
        Picture { width, height, data: out }
    }

    /// Whether nobody would see a color in it; scans of black and white pages
    /// are never quite without.
    fn is_grey(&self) -> bool {
        let faint = |p: &[u8; 3]| p[0].abs_diff(p[1]).max(p[1].abs_diff(p[2])) <= FAINT;
        self.data.as_chunks::<3>().0.iter().all(faint)
    }

    pub fn jpeg(&self, quality: u8) -> Result<Vec<u8>> {
        let mut out = vec![];
        let mut to = Encoder::new(&mut out, quality);
        to.set_sampling_factor(SamplingFactor::F_2_2);
        to.set_optimized_huffman_tables(true);
        let (width, height) = (self.width as u16, self.height as u16);
        match self.is_grey() {
            true => {
                let grey: Vec<u8> = self.data.as_chunks::<3>().0.iter().map(|p| p[1]).collect();
                to.encode(&grey, width, height, ColorType::Luma)?;
            }
            false => to.encode(&self.data, width, height, ColorType::Rgb)?,
        }
        Ok(out)
    }
}

/// The plain kind of BMP: 24 or 32 bits for each pixel, not packed.
fn bitmap(data: &[u8], sane: impl Fn(usize, usize) -> Result<()>) -> Result<Picture> {
    let int = |at: usize| data.get(at..at + 4).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let (Some(start), Some(w), Some(h), Some(kind), Some(packed)) =
        (int(10), int(18), int(22), int(26), int(30))
    else {
        bail!("the picture is damaged");
    };
    let (w, high, parts) = (w.max(0) as usize, h.unsigned_abs() as usize, (kind >> 16) as usize / 8);
    sane(w, high)?;
    if !matches!((parts, packed), (3, 0) | (4, 0 | 3)) {
        bail!("this kind of BMP is not supported");
    }
    let line = (w * parts).next_multiple_of(4);
    let rows = data
        .get(start.max(0) as usize..)
        .filter(|r| r.len() >= line * high)
        .context("the picture is damaged")?;
    let mut out = Vec::with_capacity(w * high * 3);
    for y in 0..high {
        // The last row comes first, unless the height is negative.
        let y = if h > 0 { high - 1 - y } else { y };
        for p in rows[y * line..][..w * parts].chunks_exact(parts) {
            out.extend([p[2], p[1], p[0]]);
        }
    }
    Ok(Picture { width: w, height: high, data: out })
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A picture with something on it.
    pub fn plain(width: usize, height: usize, grey: bool) -> Picture {
        let pixel = |i: usize| {
            let v = (i % 251) as u8;
            if grey { [v; 3] } else { [v, 0, 200] }
        };
        Picture { width, height, data: (0..width * height).flat_map(pixel).collect() }
    }

    #[test]
    fn grey_pictures_stay_grey() {
        let info = |p: &Picture| {
            let jpeg = p.jpeg(90).unwrap();
            let mut d = JpegDecoder::new(Cursor::new(&jpeg));
            d.decode_headers().unwrap();
            d.info().unwrap().components
        };
        assert_eq!((info(&plain(64, 64, true)), info(&plain(64, 64, false))), (1, 3));
    }

    #[test]
    fn pictures() {
        // Left half black, right half white.
        let data: Vec<u8> = (0..64 * 32).flat_map(|i| [if i % 64 < 32 { 0 } else { 255 }; 3]).collect();
        let p = Picture { width: 64, height: 32, data };
        let small = p.scaled(3);
        assert_eq!((small.width, small.height), (3, 1));
        assert_eq!(small.data, [0, 0, 0, 128, 128, 128, 255, 255, 255]);
        let p = Picture { width: 300, height: 200, data: vec![200; 300 * 200 * 3] };
        let jpeg = p.jpeg(80).unwrap();
        let again = Picture::read(&jpeg, Some(70)).unwrap();
        assert_eq!((again.width, again.height), (150, 100));
        assert!(again.scaled(70).data.iter().all(|v| v.abs_diff(200) < 3));
        for odd in
            [&b"BM"[..], b"\xff\xd8\xff", b"\x89PNG\r\n\x1a\n", b"RIFF0000WEBP", b"GIF89a", b"", &jpeg[..30]]
        {
            assert!(Picture::read(odd, None).is_err());
        }
    }
}
