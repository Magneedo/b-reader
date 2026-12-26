//! Text: shaping words, laying out paragraphs, finding places in them, and
//! drawing glyphs once into small masks. Measured in points.

use std::collections::HashMap;
use std::sync::Arc;

use swash::shape::{Direction, ShapeContext};
use swash::text::Script;
use swash::{CacheKey, FontRef};

use super::fonts::{self, Found};
use super::glyphs::Drawer;

pub const SANS: u8 = 0;
pub const SERIF: u8 = 1;
pub const MONO: u8 = 2;
/// The typeface picked for reading, when it is none of the above.
pub const CHOSEN: u8 = 3;
const ICONS: u8 = 4;
/// The first of the families that a book brings along.
pub const OWN: u8 = 5;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Style {
    pub family: u8,
    pub bold: bool,
    pub italic: bool,
    pub size: f32,
}

impl Style {
    pub const fn new(size: f32) -> Style {
        Style {
            family: SANS,
            bold: false,
            italic: false,
            size,
        }
    }
    pub const fn bold(self) -> Style {
        Style { bold: true, ..self }
    }
    pub const fn icon(size: f32) -> Style {
        Style {
            family: ICONS,
            ..Style::new(size)
        }
    }
    fn face(&self) -> usize {
        self.family as usize * 4 + self.bold as usize * 2 + self.italic as usize
    }
    fn key(&self) -> u64 {
        (self.face() as u64) << 32 | self.size.to_bits() as u64
    }
}

/// How part of a text looks.
#[derive(Clone, Copy, Debug)]
pub struct Run {
    /// Where the part ends, in bytes; it starts where the one before ended.
    pub to: usize,
    pub style: Style,
    pub color: u32,
    /// Raised by this much (superscript), or lowered when negative.
    pub rise: f32,
    /// Lines under or through the text, and a backing color (0 for none).
    pub underline: bool,
    pub strike: bool,
    pub back: u32,
    /// Room for a box in place of the text: its width, and its height above
    /// and below the baseline.
    pub room: Option<[f32; 3]>,
}

impl Run {
    pub fn new(to: usize, style: Style, color: u32) -> Run {
        Run {
            to,
            style,
            color,
            rise: 0.0,
            underline: false,
            strike: false,
            back: 0,
            room: None,
        }
    }
}

pub struct Face {
    /// Path of the file; empty for the font of icons.
    pub file: String,
    pub data: &'static [u8],
    offset: u32,
    key: CacheKey,
    /// Drawn bolder or slanted because the file has no such font.
    pub embolden: bool,
    pub slant: bool,
    /// The weight to set on a variable font.
    pub weight: Option<f32>,
}

impl Face {
    pub fn font(&self) -> FontRef<'static> {
        FontRef {
            data: self.data,
            offset: self.offset,
            key: self.key,
        }
    }
}

/// What a variable font can be set to: its weight, and its shape for a size
/// in points.
pub fn settings(weight: Option<f32>, size: f32) -> impl Iterator<Item = (&'static str, f32)> {
    weight
        .map(|w| ("wght", w))
        .into_iter()
        .chain([("opsz", size)])
}

/// A glyph to be drawn.
pub struct Wanted<'a> {
    pub face: &'a Face,
    pub id: u16,
    /// In pixels, and in points.
    pub size: f32,
    pub points: f32,
    /// How far to the right, in pixels.
    pub shift: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Glyph {
    face: u16,
    id: u16,
    x: f32,
    y: f32,
}

/// A shaped word: its glyphs and where each letter begins.
#[derive(Debug)]
pub struct Word {
    glyphs: Vec<Glyph>,
    /// Byte offset and left edge (right edge in right-to-left words).
    edges: Vec<(u32, f32)>,
    pub width: f32,
    pub right_to_left: bool,
}

impl Word {
    /// Where a line of this width ends when the word is longer: after what
    /// fits, and after one letter at least.
    fn cut(&self, width: f32) -> Option<usize> {
        let fits = match self.right_to_left {
            true => {
                let fits = |e: &&(u32, f32)| self.width - e.1 <= width;
                self.edges.iter().filter(fits).count()
            }
            false => self.edges.partition_point(|e| e.1 <= width),
        };
        self.edges.get(fits.max(2) - 1).map(|e| e.0 as usize)
    }
}

/// A glyph drawn at one size: coverage, or colors for an emoji.
pub struct Mask {
    pub width: usize,
    pub height: usize,
    pub left: i32,
    pub top: i32,
    pub colored: bool,
    pub data: Vec<u8>,
}

/// Part of a line in one style. A long chapter has tens of thousands.
#[derive(Clone, Debug)]
pub struct Piece {
    pub word: Arc<Word>,
    pub from: u32,
    /// End of the word, and of the white space after it.
    pub to: u32,
    pub end: u32,
    pub x: f32,
    /// Width of the white space after the word.
    pub space: f32,
    /// Which of the layout's runs it belongs to.
    pub run: u16,
    level: u8,
}

#[derive(Clone, Debug, Default)]
pub struct Line {
    pub from: usize,
    pub to: usize,
    pub top: f32,
    pub height: f32,
    /// Distance from the top.
    pub baseline: f32,
    pub width: f32,
    pub pieces: Vec<Piece>,
    /// Ends with a line break rather than for lack of room.
    last: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub lines: Vec<Line>,
    pub runs: Vec<Run>,
    pub width: f32,
    pub height: f32,
    /// Not all of the text fitted.
    pub cut: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Align {
    Left,
    Center,
    Right,
    Justify,
}

#[derive(Clone, Copy)]
pub struct Shape {
    pub width: f32,
    pub align: Align,
    /// Line height as a multiple of the text size.
    pub line_height: f32,
    /// More lines than this are cut off with "…".
    pub lines: usize,
}

impl Shape {
    pub fn new(width: f32) -> Shape {
        Shape {
            width,
            align: Align::Left,
            line_height: 1.35,
            lines: usize::MAX,
        }
    }
}

#[derive(Default)]
pub struct Fonts {
    faces: Vec<Face>,
    /// By family, weight and slant; None until first used.
    chosen: Vec<Option<u16>>,
    fallback: HashMap<char, Option<u16>>,
    emoji: Option<Option<u16>>,
    /// Files found before, by "family/bold/italic" or a character. Asking the
    /// system takes longer than starting the app does otherwise.
    pub known: HashMap<String, Found>,
    /// `known` has grown and should be saved.
    pub learned: bool,
    /// The family behind `CHOSEN`.
    pub family: String,
    /// Pixels to a point; lines sit on whole pixels.
    pub scale: f32,
    shaper: ShapeContext,
    words: HashMap<u64, HashMap<Box<str>, Arc<Word>>>,
    count: usize,
    masks: HashMap<MaskKey, Option<Mask>>,
    mask_bytes: usize,
}

static ICON_FONT: &[u8] = include_bytes!("../../assets/icons.otf");

/// Maps a font file into memory for good; pages are read as glyphs need them.
pub fn map(path: &str) -> Option<&'static [u8]> {
    use std::ffi::{c_int, c_void};
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn mmap(
            at: *mut c_void,
            len: usize,
            access: c_int,
            flags: c_int,
            file: c_int,
            from: i64,
        ) -> *mut c_void;
    }
    let file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len() as usize;
    const READ: c_int = 1;
    const PRIVATE: c_int = 2;
    let at = unsafe {
        mmap(
            std::ptr::null_mut(),
            len,
            READ,
            PRIVATE,
            file.as_raw_fd(),
            0,
        )
    };
    let failed = len == 0 || at as isize == -1;
    (!failed).then(|| unsafe { std::slice::from_raw_parts(at as *const u8, len) })
}

/// Brackets open the other way in text read from the right.
fn mirrored(c: char) -> char {
    let pairs = ['(', ')', '[', ']', '{', '}', '<', '>', '«', '»', '‹', '›'];
    let place = pairs.iter().position(|p| *p == c);
    place.map_or(c, |i| pairs[i ^ 1])
}

/// Follows a character that is to look like an emoji.
const EMOJI_STYLE: char = '\u{fe0f}';

fn is_joiner(c: char) -> bool {
    // Marks, joiners, variation selectors and skin tones stay with what they modify.
    matches!(c as u32, 0x300..=0x36f | 0x200c..=0x200f | 0x20d0..=0x20ff | 0xfe00..=0xfe0f
        | 0x1f3fb..=0x1f3ff | 0xe0020..=0xe007f)
}

fn is_wide(c: char) -> bool {
    matches!(c as u32, 0x2e80..=0x9fff | 0xac00..=0xd7a3 | 0xf900..=0xfaff | 0xff00..=0xff60 | 0x20000..=0x3ffff)
}

fn is_right_to_left(c: char) -> bool {
    matches!(c as u32, 0x590..=0x8ff | 0xfb1d..=0xfdff | 0xfe70..=0xfeff | 0x10800..=0x10fff | 0x1e800..=0x1efff)
}

fn script(c: char) -> Script {
    match c as u32 {
        0x370..=0x3ff => Script::Greek,
        0x400..=0x52f => Script::Cyrillic,
        0x590..=0x5ff => Script::Hebrew,
        0x600..=0x6ff | 0x750..=0x77f | 0xfb50..=0xfdff | 0xfe70..=0xfeff => Script::Arabic,
        0x900..=0x97f => Script::Devanagari,
        0x980..=0x9ff => Script::Bengali,
        0xa80..=0xaff => Script::Gujarati,
        0xb80..=0xbff => Script::Tamil,
        0xc00..=0xc7f => Script::Telugu,
        0xe00..=0xe7f => Script::Thai,
        0x3040..=0x30ff => Script::Hiragana,
        0x2e80..=0x9fff => Script::Han,
        0xac00..=0xd7a3 => Script::Hangul,
        _ => Script::Latin,
    }
}

/// Which glyph: font, number, size in pixels and quarter of a pixel.
type MaskKey = (u16, u16, u32, u8);

/// The pixel a place is in, and the quarter of it.
fn quarter(at: f32) -> (i32, u8) {
    let whole = at.floor();
    match ((at - whole) * 4.0).round() as u8 {
        4 => (whole as i32 + 1, 0),
        part => (whole as i32, part),
    }
}

impl Fonts {
    /// Which files were found, to be kept until the next start.
    pub fn remembered(&self) -> String {
        serde_json::to_string(&self.known).unwrap_or_default()
    }

    fn load(&mut self, found: &Found, bold: bool, italic: bool) -> Option<u16> {
        self.add(&found.0, map(&found.0)?, found.1, bold, italic)
    }

    fn add(
        &mut self,
        file: &str,
        data: &'static [u8],
        index: u32,
        bold: bool,
        italic: bool,
    ) -> Option<u16> {
        let font = FontRef::from_index(data, index as usize)?;
        let about = font.attributes();
        let variable = font
            .variations()
            .any(|v| v.tag() == swash::tag_from_bytes(b"wght"));
        self.faces.push(Face {
            file: file.to_string(),
            data,
            offset: font.offset,
            key: font.key,
            embolden: bold && !variable && about.weight().0 < 600,
            slant: italic && about.style() == swash::Style::Normal,
            weight: variable.then_some(if bold { 700.0 } else { 400.0 }),
        });
        Some(self.faces.len() as u16 - 1)
    }

    /// Adds a font of a book; its family can then be asked for in all looks.
    pub fn install(&mut self, family: u8, bold: bool, italic: bool, data: &'static [u8]) -> bool {
        let Some(face) = self.add("", data, 0, bold, italic) else {
            return false;
        };
        // It is what the book says it is.
        let own = &mut self.faces[face as usize];
        (own.embolden, own.slant) = (false, false);
        let look = Style {
            bold,
            italic,
            family,
            size: 0.0,
        };
        *self.slot(look) = Some(face);
        true
    }

    fn slot(&mut self, style: Style) -> &mut Option<u16> {
        let i = style.face();
        self.chosen.resize(self.chosen.len().max(i + 4), None);
        &mut self.chosen[i]
    }

    fn locate(&mut self, key: String, find: impl FnOnce() -> Option<Found>) -> Option<Found> {
        if let Some(found) = self.known.get(&key)
            && std::path::Path::new(&found.0).exists()
        {
            return Some(found.clone());
        }
        let found = find()?;
        self.known.insert(key, found.clone());
        self.learned = true;
        Some(found)
    }

    /// The font of a style. Without any font there is nothing to show at all.
    fn face(&mut self, style: Style) -> u16 {
        if let Some(face) = *self.slot(style) {
            return face;
        }
        let (bold, italic) = (style.bold, style.italic);
        let face = if style.family == ICONS {
            self.add("", ICON_FONT, 0, false, false)
        } else if style.family >= OWN {
            // One of the looks the book has, changed to this one.
            let all = &self.chosen[style.family as usize * 4..][..4];
            let near = [bold as usize * 2, italic as usize, 0, 1, 2, 3];
            let data = near.iter().find_map(|i| all[*i]);
            let data = data.map_or(ICON_FONT, |face| self.faces[face as usize].data);
            self.add("", data, 0, bold, italic)
        } else {
            let family = match style.family {
                SERIF => "serif".to_string(),
                MONO => "monospace".to_string(),
                CHOSEN => self.family.clone(),
                _ => "sans-serif".to_string(),
            };
            let key = format!("{family}/{}/{}", bold as u8, italic as u8);
            let found = self.locate(key, || fonts::find(&family, bold, italic, None));
            found.and_then(|f| self.load(&f, bold, italic))
        };
        let face = face.or_else(|| self.add("", ICON_FONT, 0, false, false));
        let face = face.expect("the built-in font");
        *self.slot(style) = Some(face);
        face
    }

    /// Changes the typeface behind `CHOSEN`.
    pub fn choose(&mut self, family: &str) {
        if self.family != family {
            self.family = family.to_string();
            let chosen = self.chosen.iter_mut().skip(CHOSEN as usize * 4);
            chosen.take(4).for_each(|face| *face = None);
            self.words
                .retain(|key, _| (key >> 32) as usize / 4 != CHOSEN as usize);
        }
    }

    fn has(&self, face: u16, c: char) -> bool {
        self.faces[face as usize].font().charmap().map(c) != 0
    }

    fn emoji(&mut self) -> Option<u16> {
        if self.emoji.is_none() {
            let find = || fonts::find("emoji", false, false, Some('😀'));
            let found = self.locate("emoji".into(), find);
            self.emoji = Some(found.and_then(|f| self.load(&f, false, false)));
        }
        self.emoji?
    }

    /// The font to draw `c` in: the style's own, or one that has it.
    fn face_with(&mut self, own: u16, c: char, emoji: bool) -> u16 {
        if emoji && let Some(face) = self.emoji().filter(|&f| self.has(f, c)) {
            return face;
        }
        if c.is_control() || self.has(own, c) {
            return own;
        }
        if let Some(found) = self.fallback.get(&c) {
            return found.unwrap_or(own);
        }
        // Most missing characters come in runs: try the fonts in use first.
        let loaded = (0..self.faces.len() as u16).rev();
        let used = loaded
            .filter(|f| self.fallback.values().any(|v| *v == Some(*f)))
            .find(|&f| self.has(f, c));
        let face = used.or_else(|| {
            let key = format!("U+{:X}", c as u32);
            let find = || fonts::find("sans-serif", false, false, Some(c));
            let found = self.locate(key, find)?;
            self.load(&found, false, false).filter(|&f| self.has(f, c))
        });
        self.fallback.insert(c, face);
        face.unwrap_or(own)
    }

    /// Ascent and descent of a style.
    pub fn metrics(&mut self, style: Style) -> (f32, f32) {
        let face = self.face(style);
        let m = self.faces[face as usize].font().metrics(&[]);
        let scale = style.size / (m.units_per_em as f32).max(1.0);
        (m.ascent * scale, m.descent.abs() * scale)
    }

    /// The shaped form of `text`, which holds no line breaks.
    pub fn word(&mut self, style: Style, text: &str, right_to_left: bool) -> Arc<Word> {
        let key = style.key() | (right_to_left as u64) << 63;
        if let Some(word) = self.words.get(&key).and_then(|w| w.get(text)) {
            return word.clone();
        }
        if self.count > 30_000 {
            self.words.clear();
            self.count = 0;
        }
        let word = Arc::new(self.shape(style, text, right_to_left));
        let words = self.words.entry(key).or_default();
        words.insert(text.into(), word.clone());
        self.count += 1;
        word
    }

    /// The start of a word that may go on for many lines: enough of it to see
    /// where a line of this width ends, or all of it. `before` is how much the
    /// line before it took.
    fn start(
        &mut self,
        style: Style,
        text: &str,
        right_to_left: bool,
        width: f32,
        before: usize,
    ) -> Arc<Word> {
        let mut len = (before * 2 + 16).max(64);
        while len < text.len() {
            let to = text.floor_char_boundary(len);
            let word = self.shape(style, &text[..to], right_to_left);
            // As much again behind the cut, as letters change with the next.
            if word.width > width + 0.01 && word.cut(width).is_some_and(|cut| cut * 2 <= to) {
                return Arc::new(word);
            }
            len *= 2;
        }
        self.word(style, text, right_to_left)
    }

    fn shape(&mut self, style: Style, text: &str, right_to_left: bool) -> Word {
        let own = self.face(style);
        // Parts of the word by the font that has their characters.
        let mut parts: Vec<(usize, u16)> = vec![];
        for (at, c) in text.char_indices() {
            if is_joiner(c) && !parts.is_empty() {
                continue;
            }
            let next = text[at + c.len_utf8()..].chars().next();
            let emoji = next == Some(EMOJI_STYLE) || matches!(c as u32, 0x1f000..=0x1faff);
            let face = match style.family {
                ICONS => own,
                _ => self.face_with(own, c, emoji),
            };
            if parts.last().is_none_or(|p| p.1 != face) {
                parts.push((at, face));
            }
        }
        let mut word = Word {
            glyphs: vec![],
            edges: vec![],
            width: 0.0,
            right_to_left,
        };
        let mut clusters: Vec<(u32, f32, Vec<Glyph>)> = vec![];
        for (i, &(from, face)) in parts.iter().enumerate() {
            let to = parts.get(i + 1).map_or(text.len(), |p| p.0);
            let part = &text[from..to];
            let f = &self.faces[face as usize];
            let mut shaper = self
                .shaper
                .builder(f.font())
                .script(script(part.chars().next().unwrap_or(' ')))
                .direction(match right_to_left {
                    true => Direction::RightToLeft,
                    false => Direction::LeftToRight,
                })
                .size(style.size)
                .variations(settings(f.weight, style.size))
                .build();
            // The emoji font joins characters only without these in between.
            let emoji = self.emoji == Some(Some(face)) && part.contains(EMOJI_STYLE);
            match (emoji, right_to_left) {
                (true, _) => shaper.add_str(&part.replace(EMOJI_STYLE, "")),
                (_, true) => shaper.add_str(&part.chars().map(mirrored).collect::<String>()),
                _ => shaper.add_str(part),
            }
            let place = |at: usize| match emoji {
                true => {
                    let mut kept = part.char_indices().filter(|c| c.1 != EMOJI_STYLE);
                    let mut size = 0;
                    let after = kept.find(|c| {
                        size += c.1.len_utf8();
                        size > at
                    });
                    after.map_or(part.len(), |c| c.0)
                }
                false => at,
            };
            shaper.shape_with(|cluster| {
                let (mut x, mut glyphs) = (0.0, vec![]);
                // A mark that the font lacks is left out, not drawn as a box.
                let any = cluster.glyphs.iter().any(|g| g.id != 0);
                for g in cluster.glyphs.iter().filter(|g| g.id != 0 || !any) {
                    glyphs.push(Glyph {
                        face,
                        id: g.id,
                        x: x + g.x,
                        y: g.y,
                    });
                    x += g.advance;
                }
                clusters.push((
                    (from + place(cluster.source.start as usize)) as u32,
                    x,
                    glyphs,
                ));
            });
        }
        word.width = clusters.iter().map(|c| c.1).sum();
        let mut x = if right_to_left { word.width } else { 0.0 };
        for (at, advance, glyphs) in clusters {
            word.edges.push((at, x));
            let left = if right_to_left { x - advance } else { x };
            word.glyphs
                .extend(glyphs.into_iter().map(|g| Glyph { x: left + g.x, ..g }));
            x = if right_to_left { left } else { x + advance };
        }
        word
    }

    /// Has the glyphs of these words ready for [`Fonts::draw`]; they come with
    /// their sizes and places in pixels.
    pub fn prepare<'a>(&mut self, words: impl Iterator<Item = (&'a Word, f32, f32)>) {
        let scale = self.scale;
        let glyphs = words.flat_map(|(word, size, x)| {
            let key = move |g: &Glyph| (g.face, g.id, size.to_bits(), quarter(x + g.x * scale).1);
            word.glyphs.iter().map(key)
        });
        if self.mask_bytes > 6 << 20 {
            self.masks.clear();
            self.mask_bytes = 0;
        }
        let mut missing: Vec<MaskKey> = glyphs.filter(|k| !self.masks.contains_key(k)).collect();
        missing.sort_unstable();
        missing.dedup();
        let faces = &self.faces;
        let draw = |keys: &[MaskKey]| {
            let mut drawer = Drawer::default();
            let mask = |key: &MaskKey| {
                let size = f32::from_bits(key.2);
                let wanted = Wanted {
                    face: &faces[key.0 as usize],
                    id: key.1,
                    size,
                    points: size / scale,
                    shift: key.3 as f32 / 4.0,
                };
                (*key, drawer.draw(wanted))
            };
            keys.iter().map(mask).collect::<Vec<_>>()
        };
        // Many at once only when a page appears; then every core helps.
        let done: Vec<_> = match missing.len() {
            0 => return,
            1..64 => draw(&missing),
            many => std::thread::scope(|s| {
                let parts = missing.chunks(many.div_ceil(4));
                let threads: Vec<_> = parts.map(|part| s.spawn(move || draw(part))).collect();
                let done = threads.into_iter().filter_map(|t| t.join().ok());
                done.flatten().collect()
            }),
        };
        for (key, mask) in done {
            self.mask_bytes += mask.as_ref().map_or(0, |m| m.data.len()) + 64;
            self.masks.insert(key, mask);
        }
    }

    /// Calls `draw` with every glyph of a word whose baseline starts at pixel
    /// (x, y), and with the pixel its top left corner goes to.
    pub fn draw(
        &self,
        word: &Word,
        size: f32,
        x: f32,
        y: f32,
        mut draw: impl FnMut(i32, i32, &Mask),
    ) {
        for g in &word.glyphs {
            let (whole, part) = quarter(x + g.x * self.scale);
            let mask = self.masks.get(&(g.face, g.id, size.to_bits(), part));
            if let Some(Some(mask)) = mask {
                let top = (y - g.y * self.scale).round() as i32 - mask.top;
                draw(whole + mask.left, top, mask);
            }
        }
    }

    pub fn width(&mut self, style: Style, text: &str) -> f32 {
        self.word(style, text, false).width
    }

    /// Lays out `text`; `runs` say how its parts look.
    pub fn layout(&mut self, text: &str, runs: &[Run], shape: Shape) -> Layout {
        let mut out = Layout::default();
        let levels = text.chars().any(is_right_to_left).then(|| {
            let info = unicode_bidi::BidiInfo::new(text, None);
            info.levels.iter().map(|l| l.number()).collect::<Vec<u8>>()
        });
        let level = |at: usize| {
            levels
                .as_ref()
                .map_or(0, |l| l.get(at).copied().unwrap_or(0))
        };
        let mut line = Line::default();
        let mut width = 0.0;
        let (mut at, mut run) = (0, 0);
        let finish =
            |line: &mut Line, to: usize, last: bool, out: &mut Layout, fonts: &mut Fonts| {
                line.to = to;
                line.last = last;
                let next = Line {
                    from: to,
                    ..Default::default()
                };
                let mut done = std::mem::replace(line, next);
                let empty = runs.get(
                    runs.partition_point(|r| r.to <= done.from)
                        .min(runs.len().max(1) - 1),
                );
                fonts.measure(&mut done, runs, empty.map(|r| r.style), shape.line_height);
                done.top = out.height;
                out.height += done.height;
                out.lines.push(done);
            };
        while at < text.len() {
            while run + 1 < runs.len() && runs[run].to <= at {
                run += 1;
            }
            let Some(&look) = runs.get(run) else { break };
            let end = if run + 1 == runs.len() {
                text.len()
            } else {
                look.to.min(text.len())
            };
            if text[at..].starts_with('\n') {
                finish(&mut line, at + 1, true, &mut out, self);
                width = 0.0;
                at += 1;
                if out.lines.len() >= shape.lines && at < text.len() {
                    out.cut = true;
                    break;
                }
                continue;
            }
            // The next word, then the white space after it.
            let base = level(at);
            let mut to = at;
            let mut hyphen = false;
            let mut last = ' ';
            for c in text[at..end].chars() {
                let break_before = is_wide(c)
                    && !"、。，．）」』】〉》！？：；ー々ぁぃぅぇぉっゃゅょァィゥェォッャュョ"
                        .contains(c)
                    || is_wide(last)
                        && !"（「『【〈《".contains(last)
                        && !is_joiner(c)
                        && !is_wide(c)
                        && c.is_alphanumeric();
                if to > at
                    && (break_before
                        || matches!(last, '-' | '–' | '—' | '/')
                            && c.is_alphabetic()
                            && to - at > 1
                        || level(to) != base)
                {
                    break;
                }
                if c == '\u{ad}' {
                    hyphen = true;
                    break;
                }
                if c == '\n'
                    || c.is_whitespace() && !matches!(c, '\u{a0}' | '\u{202f}' | '\u{2007}')
                    || c == '\u{200b}'
                {
                    break;
                }
                to += c.len_utf8();
                last = c;
            }
            let word_end = to;
            let mut spaces = 0;
            if hyphen {
                to += '\u{ad}'.len_utf8();
            }
            for c in text[to..end].chars() {
                if c == '\n'
                    || !(c.is_whitespace() || c == '\u{200b}')
                    || matches!(c, '\u{a0}' | '\u{202f}' | '\u{2007}')
                {
                    break;
                }
                spaces += match c {
                    '\t' => 4,
                    '\u{200b}' => 0,
                    _ => 1,
                };
                to += c.len_utf8();
            }
            let backwards = base % 2 == 1;
            let word = match look.room {
                Some([width, ..]) => Arc::new(Word {
                    glyphs: vec![],
                    edges: vec![(0, 0.0)],
                    width,
                    right_to_left: backwards,
                }),
                None => self.word(look.style, &text[at..word_end], backwards),
            };
            // No break inside a word that goes on in another style.
            let glued = line.pieces.last().is_some_and(|p| {
                p.end == p.to
                    && look.room.or(runs[p.run as usize].room).is_none()
                    && !hyphenated(text, p)
                    && !text[..at].ends_with(['-', '–', '—', '/'])
                    && !is_wide(text[at..].chars().next().unwrap_or(' '))
            });
            if width + word.width > shape.width + 0.01 && !line.pieces.is_empty() {
                let mut moved = vec![];
                if glued {
                    // Take the start of the word along to the next line.
                    while line.pieces.len() > 1
                        && line.pieces[line.pieces.len() - 2].end
                            == line.pieces[line.pieces.len() - 2].to
                        && !text[..line.pieces[line.pieces.len() - 1].from as usize]
                            .ends_with(['-', '–', '—', '/', '\u{ad}'])
                    {
                        moved.push(line.pieces.remove(line.pieces.len() - 1));
                    }
                    if line.pieces.len() > 1 {
                        moved.push(line.pieces.remove(line.pieces.len() - 1));
                    } else {
                        line.pieces.extend(moved.drain(..).rev());
                    }
                }
                let cut = moved.last().map_or(at, |p| p.from as usize);
                if line.pieces.last().is_some_and(|p| hyphenated(text, p)) {
                    let p = &line.pieces[line.pieces.len() - 1];
                    let with = format!("{}-", &text[p.from as usize..p.to as usize]);
                    let (style, level) = (runs[p.run as usize].style, p.level);
                    let i = line.pieces.len() - 1;
                    line.pieces[i].word = self.word(style, &with, level % 2 == 1);
                }
                if out.lines.len() + 1 >= shape.lines {
                    line.pieces.extend(moved.into_iter().rev());
                    self.ellipsis(&mut line, text, runs, shape.width);
                    out.cut = true;
                    break;
                }
                finish(&mut line, cut, false, &mut out, self);
                width = 0.0;
                for mut p in moved.into_iter().rev() {
                    p.x = width;
                    width += p.word.width + p.space;
                    line.pieces.push(p);
                }
            }
            let mut piece = Piece {
                space: spaces as f32
                    * if spaces > 0 {
                        self.width(look.style, " ")
                    } else {
                        0.0
                    },
                word,
                from: at as u32,
                to: word_end as u32,
                end: to as u32,
                x: width,
                run: run as u16,
                level: base,
            };
            // A word wider than the line is cut into lines of its own.
            while piece.word.width > shape.width + 0.01 && line.pieces.is_empty() {
                let Some(cut) = piece.word.cut(shape.width) else {
                    break;
                };
                let part = piece.from as usize..piece.to as usize;
                let cut = part.start + cut;
                if cut <= part.start || cut >= part.end {
                    break;
                }
                if out.lines.len() + 1 >= shape.lines {
                    // The last line has all that is left.
                    piece.word = self.word(look.style, &text[part], backwards);
                    break;
                }
                line.pieces.push(Piece {
                    word: self.word(look.style, &text[part.start..cut], backwards),
                    to: cut as u32,
                    end: cut as u32,
                    space: 0.0,
                    ..piece.clone()
                });
                finish(&mut line, cut, false, &mut out, self);
                let rest = &text[cut..part.end];
                piece.word = self.start(look.style, rest, backwards, shape.width, cut - part.start);
                piece.from = cut as u32;
            }
            width = piece.x + piece.word.width + piece.space;
            line.pieces.push(piece);
            at = to.max(
                at + text[at..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8)
                    .min(if to == at { 4 } else { 0 }),
            );
        }
        if !line.pieces.is_empty() || out.lines.is_empty() || text.ends_with('\n') && !out.cut {
            if line.width == 0.0 && shape.lines == 1 && width > shape.width + 0.01 {
                self.ellipsis(&mut line, text, runs, shape.width);
                out.cut = true;
            }
            finish(&mut line, text.len(), true, &mut out, self);
        }
        for line in &mut out.lines {
            arrange(line, shape, levels.is_some());
            out.width = out.width.max(line.width);
        }
        out.runs = runs.to_vec();
        out
    }

    /// Height and baseline of a line: the tallest of its styles.
    fn measure(&mut self, line: &mut Line, runs: &[Run], empty: Option<Style>, line_height: f32) {
        let (mut above, mut below) = (0f32, 0f32);
        let looks = line.pieces.iter().map(|p| &runs[p.run as usize]);
        for [_, up, down] in looks.clone().filter_map(|r| r.room) {
            (above, below) = (above.max(up), below.max(down));
        }
        let styles = looks.filter(|r| r.room.is_none()).map(|r| r.style);
        let mut styles: Vec<Style> = styles.collect();
        styles.dedup();
        if line.pieces.is_empty() {
            styles.extend(empty);
        }
        for style in styles {
            let (ascent, descent) = self.metrics(style);
            let room = style.size * line_height - ascent - descent;
            above = above.max(ascent + room / 2.0);
            below = below.max(descent + room / 2.0);
        }
        let scale = if self.scale > 0.0 { self.scale } else { 1.0 };
        line.height = ((above + below) * scale).round() / scale;
        line.baseline = (above * scale).round() / scale;
    }

    /// Ends a line that goes on with "…".
    fn ellipsis(&mut self, line: &mut Line, text: &str, runs: &[Run], width: f32) {
        let Some(style) = line.pieces.last().map(|p| runs[p.run as usize].style) else {
            return;
        };
        let dots = self.word(style, "…", false);
        while let Some(p) = line.pieces.last() {
            let room = width - p.x - dots.width;
            if p.word.width <= room || p.word.edges.len() <= 1 && line.pieces.len() == 1 {
                break;
            }
            let fits = p.word.edges.partition_point(|e| e.1 <= room);
            if fits <= 1 || p.word.right_to_left {
                if line.pieces.len() == 1 {
                    break;
                }
                line.pieces.pop();
                continue;
            }
            let last = line.pieces.len() - 1;
            let p = &mut line.pieces[last];
            let (cut, _) = p.word.edges[fits - 1];
            let (from, to) = (p.from as usize, (p.from + cut) as usize);
            p.word = self.word(runs[p.run as usize].style, &text[from..to], false);
            p.to = p.from + cut;
            p.end = p.to;
            break;
        }
        if let Some(p) = line.pieces.last_mut() {
            p.space = 0.0;
            let dots = Piece {
                word: dots,
                x: p.x + p.word.width,
                from: p.to,
                to: p.to,
                end: p.to,
                ..p.clone()
            };
            line.pieces.push(dots);
        }
    }
}

fn hyphenated(text: &str, p: &Piece) -> bool {
    text[p.to as usize..p.end as usize].starts_with('\u{ad}')
}

/// Puts a line's words where they are seen: right-to-left parts reversed,
/// then centered or stretched.
fn arrange(line: &mut Line, shape: Shape, mixed: bool) {
    let count = line.pieces.len();
    if let Some(p) = line.pieces.last_mut() {
        line.width = p.x + p.word.width;
    }
    let extra = shape.width - line.width;
    let gaps = line.pieces[..count.max(1) - 1]
        .iter()
        .filter(|p| p.space > 0.0)
        .count();
    let stretch = match shape.align {
        Align::Justify if !line.last && gaps > 0 && extra > 0.0 && extra < shape.width * 0.4 => {
            extra / gaps as f32
        }
        _ => 0.0,
    };
    let mut order: Vec<usize> = (0..count).collect();
    let mut to_right = false;
    if mixed && count > 0 {
        let highest = line.pieces.iter().map(|p| p.level).max().unwrap_or(0);
        to_right = line.pieces.iter().all(|p| p.level > 0) && line.pieces[0].level % 2 == 1;
        for level in (1..=highest).rev() {
            let mut i = 0;
            while i < count {
                if line.pieces[order[i]].level >= level {
                    let end = (i..count)
                        .take_while(|&j| line.pieces[order[j]].level >= level)
                        .last();
                    let end = end.unwrap_or(i) + 1;
                    order[i..end].reverse();
                    i = end;
                } else {
                    i += 1;
                }
            }
        }
    }
    let mut x = match shape.align {
        Align::Center => extra.max(0.0) / 2.0,
        Align::Right => extra.max(0.0),
        _ if to_right && stretch == 0.0 => extra.max(0.0),
        _ => 0.0,
    };
    let mut spaces: Vec<(u8, f32)> = line.pieces.iter().map(|p| (p.level, p.space)).collect();
    for (i, space) in spaces.iter_mut().enumerate() {
        match i + 1 == count {
            true => space.1 = 0.0,
            false if space.1 > 0.0 => space.1 += stretch,
            false => {}
        }
    }
    for i in order {
        let p = &mut line.pieces[i];
        // White space follows its word in the direction of reading; at the end
        // of a part that is read the other way it comes before the next word.
        let own = spaces.get(i + 1).is_none_or(|next| next.0 >= p.level);
        let after = if own { spaces[i].1 } else { 0.0 };
        let before = i.checked_sub(1).map(|i| spaces[i]);
        let before = before.filter(|b| b.0 > p.level).map_or(0.0, |b| b.1);
        let (left, right) = match p.level % 2 {
            0 => (before, after),
            _ => (after, before),
        };
        if i + 1 < count {
            p.space = spaces[i].1;
        }
        p.x = x + left;
        x = p.x + p.word.width + right;
    }
    if stretch > 0.0 {
        line.width = shape.width;
    }
}

impl Piece {
    /// Where the letter at byte `at` begins, from the start of the line.
    fn edge(&self, at: u32) -> f32 {
        let backwards = self.word.right_to_left;
        let end = if backwards { 0.0 } else { self.word.width };
        if at >= self.to {
            return self.x + end;
        }
        let at = at - self.from;
        let i = self.word.edges.partition_point(|e| e.0 <= at);
        self.x + self.word.edges.get(i.max(1) - 1).map_or(0.0, |e| e.1)
    }
}

impl Layout {
    /// The byte offset of the letter boundary nearest to a point.
    pub fn at(&self, x: f32, y: f32) -> usize {
        let line = self.lines.partition_point(|l| l.top + l.height <= y);
        let Some(line) = self.lines.get(line).or(self.lines.last()) else {
            return 0;
        };
        let mut best = (f32::MAX, line.from as u32);
        for p in &line.pieces {
            let edges = p.word.edges.iter().map(|e| (e.1, p.from + e.0));
            let end = if p.word.right_to_left {
                0.0
            } else {
                p.word.width
            };
            for (edge, at) in edges.chain([(end, p.to)]) {
                let distance = (p.x + edge - x).abs();
                if distance < best.0 {
                    best = (distance, at);
                }
            }
        }
        best.1 as usize
    }

    pub fn line_of(&self, at: usize) -> usize {
        let i = self.lines.partition_point(|l| l.to <= at);
        i.min(self.lines.len().max(1) - 1)
    }

    /// Where a text cursor stands before byte `at`: x, top and height.
    pub fn cursor(&self, at: usize) -> (f32, f32, f32) {
        let Some(line) = self.lines.get(self.line_of(at)) else {
            return (0.0, 0.0, 0.0);
        };
        let at = at as u32;
        let piece = line
            .pieces
            .iter()
            .find(|p| at < p.end)
            .or(line.pieces.last());
        let x = piece.map_or(0.0, |p| match at > p.to {
            // Between spaces.
            true => {
                p.x + p.word.width + p.space * (at - p.to) as f32 / (p.end - p.to).max(1) as f32
            }
            false => p.edge(at),
        });
        (x, line.top, line.height)
    }

    /// The boxes that cover bytes `from..to`: x, y, width and height.
    pub fn boxes(&self, from: usize, to: usize) -> Vec<[f32; 4]> {
        let (first, last) = (from as u32, to as u32);
        let mut out: Vec<[f32; 4]> = vec![];
        for line in self.lines.iter().filter(|l| l.from < to && l.to > from) {
            let start = out.len();
            for p in line
                .pieces
                .iter()
                .filter(|p| p.from < last && p.end > first)
            {
                let (a, b) = (p.edge(first.max(p.from)), p.edge(last.min(p.to)));
                let mut right = a.max(b);
                if last > p.to && !p.word.right_to_left && (p.end as usize) < line.to {
                    right += p.space;
                }
                let left = a.min(b);
                match out[start..].last_mut() {
                    Some(l) if (l[0] + l[2] - left).abs() < 1.0 => l[2] = right - l[0],
                    _ => out.push([left, line.top, right - left, line.height]),
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_words_are_cut_as_if_shaped_whole() {
        let mut fonts = Fonts::default();
        let style = Style::new(18.0);
        for unit in [
            "Zm9vYmFyMTIzfi",
            "ภาษาไทยเป็นภาษาที่",
            "العربيةلغةجميلة",
            "e\u{301}a\u{308}",
            "👨‍👩‍👧‍👦",
            "iiiil",
        ] {
            for (width, len) in [(10.0, 500), (80.0, 1500), (700.0, 3000), (3000.0, 3000)] {
                let text = unit.repeat(len / unit.len());
                let runs = [Run::new(text.len(), style, 0)];
                let layout = fonts.layout(&text, &runs, Shape::new(width));
                let mut from = 0;
                for line in &layout.lines {
                    let rest = fonts.word(style, &text[from..], is_right_to_left(first(unit)));
                    let cut = rest.cut(width).filter(|_| rest.width > width + 0.01);
                    let to = cut.map_or(text.len(), |cut| from + cut);
                    assert_eq!((line.from, line.to), (from, to), "{unit} {width}");
                    from = to;
                }
                assert_eq!(from, text.len());
            }
        }
    }

    fn first(text: &str) -> char {
        text.chars().next().unwrap()
    }

    #[test]
    fn long_words_are_not_shaped_again_for_each_line() {
        let mut fonts = Fonts::default();
        let text = "Zm9vYmFyMTIz".repeat(2000);
        let runs = [Run::new(text.len(), Style::new(18.0), 0)];
        let layout = fonts.layout(&text, &runs, Shape::new(300.0));
        assert!(layout.lines.len() > 500);
        // Every line, the word as a whole, and what is left at the end.
        let shaped = fonts.words.values().flat_map(|w| w.keys());
        assert!(shaped.map(|w| w.len()).sum::<usize>() < text.len() * 3);
        // What does not fit in the lines there are is kept.
        let two = Shape {
            lines: 2,
            ..Shape::new(300.0)
        };
        let layout = fonts.layout(&text, &runs, two);
        assert_eq!(layout.lines.len(), 2);
        assert_eq!(layout.lines[1].pieces[0].to as usize, text.len());
    }
}
