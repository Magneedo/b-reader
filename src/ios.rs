//! The app on iOS: what `ios/brenreader.h` says the Swift shell calls, and what
//! the rest of the app has the system do.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr::null;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use swash::{FontRef, StringId};

use crate::app::Shell;
use crate::net::{Request, Transfer, Trouble};
use crate::ui::text::{Mask, Wanted};
use crate::ui::{Event, Key, Mods, System};
use crate::{db, jobs, sync};

#[repr(C)]
pub struct Field {
    id: u64,
    place: [f32; 4],
    size: f32,
    text: *const c_char,
    hint: *const c_char,
    secret: bool,
    address: bool,
    lines: bool,
}

#[repr(C)]
struct Glyph {
    file: *const c_char,
    name: *const c_char,
    data: *const u8,
    length: usize,
    key: u64,
    weight: f32,
    optical: f32,
    size: f32,
    shift: f32,
    id: u16,
    embolden: bool,
    slant: bool,
}

#[repr(C)]
#[derive(Default)]
struct Drawn {
    width: i32,
    height: i32,
    left: i32,
    top: i32,
    colored: bool,
}

#[repr(C)]
struct Sent {
    url: *const c_char,
    headers: *const c_char,
    form: *const c_char,
    follow: bool,
}

unsafe extern "C" {
    fn ios_wake();
    fn ios_copy(text: *const c_char);
    fn ios_paste() -> *mut c_char;
    fn ios_open(url: *const c_char);
    fn ios_pick();
    fn ios_font(
        family: *const c_char,
        bold: bool,
        italic: bool,
        with: u32,
        file: *mut c_char,
        name: *mut c_char,
        room: usize,
    ) -> bool;
    fn ios_glyph(glyph: *const Glyph, mask: *mut Drawn) -> *mut u8;
    fn ios_send(request: *const Sent, to: *mut c_void) -> i32;
    fn free(memory: *mut c_void);
}

fn c_text(text: &str) -> CString {
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

/// # Safety
/// `text` must be null or end with a zero.
unsafe fn rust_text(text: *const c_char) -> String {
    match text.is_null() {
        true => String::new(),
        false => unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned(),
    }
}

struct Phone;

impl System for Phone {
    fn copy(&mut self, text: &str) {
        unsafe { ios_copy(c_text(text).as_ptr()) };
    }

    fn paste(&mut self) -> Option<String> {
        unsafe {
            let text = ios_paste();
            let copy = (!text.is_null()).then(|| rust_text(text));
            free(text.cast());
            copy
        }
    }

    fn open(&mut self, url: &str) {
        unsafe { ios_open(c_text(url).as_ptr()) };
    }

    fn pick(&mut self) -> bool {
        unsafe { ios_pick() };
        true
    }
}

// --- What the shell calls ---

thread_local! {
    static SHELL: RefCell<Option<Shell>> = const { RefCell::new(None) };
    /// The text field shown, and its texts.
    static FIELD: RefCell<Option<(Field, [CString; 2])>> = const { RefCell::new(None) };
}

fn shell<T: Default>(work: impl FnOnce(&mut Shell) -> T) -> T {
    SHELL
        .with_borrow_mut(|s| s.as_mut().map(work))
        .unwrap_or_default()
}

/// Points of the screen to a point of the interface.
fn factor(shell: &Shell) -> f32 {
    shell.ui.device() / shell.ui.canvas.scale
}

#[unsafe(no_mangle)]
unsafe extern "C" fn br_start(data: *const c_char, cache: *const c_char) -> bool {
    let _ = jobs::WAKE.set(Box::new(|| unsafe { ios_wake() }));
    let (data, cache) = unsafe { (rust_text(data), rust_text(cache)) };
    let shell = Shell::new(Box::new(Phone), &data, &cache).ok();
    SHELL.with_borrow_mut(|s| *s = shell);
    SHELL.with_borrow(|s| s.is_some())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn br_resize(w: i32, h: i32, scale: f32, insets: &[f32; 4], keyboard: f32) {
    shell(|s| {
        s.ui.resize(w, h, scale);
        let factor = factor(s);
        s.ui.insets = insets.map(|i| i * factor);
        s.ui.keyboard = keyboard * factor;
        s.news();
    });
}

#[unsafe(no_mangle)]
extern "C" fn br_pointer(what: i32, finger: u64, x: f32, y: f32) {
    shell(|s| {
        let factor = factor(s);
        let at = (x * factor, y * factor);
        s.event(match what {
            0 => Event::Move(finger, at),
            1 => Event::Down(finger, at),
            2 => Event::Up(finger),
            3 => Event::Cancel,
            4 => Event::Leave,
            5 => Event::Secondary,
            6 => Event::Wheel(at, true),
            7 => Event::WheelEnd,
            _ => Event::Zoom(x),
        });
    });
}

#[unsafe(no_mangle)]
unsafe extern "C" fn br_key(
    key: u32,
    text: *const c_char,
    shift: bool,
    ctrl: bool,
    alt: bool,
    logo: bool,
) {
    let key = match key {
        0x08 => Key::Backspace,
        0x09 => Key::Tab,
        0x0d => Key::Enter,
        0x1b => Key::Escape,
        0x7f => Key::Delete,
        0xf700 => Key::Up,
        0xf701 => Key::Down,
        0xf702 => Key::Left,
        0xf703 => Key::Right,
        0xf729 => Key::Home,
        0xf72b => Key::End,
        0xf72c => Key::PageUp,
        0xf72d => Key::PageDown,
        _ => Key::Char(char::from_u32(key).unwrap_or_default()),
    };
    shell(|s| {
        // An iPad's Command key does what Control does elsewhere.
        s.ui.mods = Mods {
            ctrl: ctrl || logo,
            alt,
            shift,
            logo: false,
        };
        s.event(Event::Key(key, unsafe { rust_text(text) }));
        s.ui.mods = Mods::default();
    });
}

#[unsafe(no_mangle)]
unsafe extern "C" fn br_text(text: *const c_char) {
    shell(|s| {
        s.event(match text.is_null() {
            true => Event::Submit,
            false => Event::Replace(unsafe { rust_text(text) }),
        })
    });
}

#[unsafe(no_mangle)]
extern "C" fn br_settle() -> bool {
    shell(|s| {
        s.settle();
        !s.ui.canvas.changed().is_empty()
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn br_paint(pixels: *mut u32, stride: usize, size: usize, age: usize) {
    let pixels = unsafe { std::slice::from_raw_parts_mut(pixels, size) };
    shell(|s| {
        s.ui.canvas.paint(&mut s.ui.fonts, pixels, stride, age);
    });
    jobs::begin();
}

#[unsafe(no_mangle)]
extern "C" fn br_next() -> f64 {
    let wait = |at: Instant| at.saturating_duration_since(Instant::now());
    let next = SHELL.with_borrow(|s| s.as_ref().and_then(Shell::next));
    next.map(wait).as_ref().map_or(-1.0, Duration::as_secs_f64)
}

#[unsafe(no_mangle)]
extern "C" fn br_tick() {
    shell(Shell::tick);
}

#[unsafe(no_mangle)]
extern "C" fn br_news() {
    shell(Shell::news);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn br_open(paths: *const c_char) {
    let paths = unsafe { rust_text(paths) };
    shell(|s| {
        s.close();
        s.app.add_files(paths.lines().map(Into::into).collect());
        s.news();
    });
}

#[unsafe(no_mangle)]
extern "C" fn br_close() {
    shell(Shell::close);
    jobs::finish();
}

/// Sends the last changes, for some seconds at most, and tidies up; not for the
/// main thread.
#[unsafe(no_mangle)]
extern "C" fn br_send() {
    sync::last();
    db::tidy();
}

#[unsafe(no_mangle)]
extern "C" fn br_light() -> bool {
    shell(|s| s.is_light())
}

#[unsafe(no_mangle)]
extern "C" fn br_field_shown() -> *const Field {
    let field = shell(|s| {
        let (factor, f) = (factor(s), s.ui.native.as_ref()?);
        let texts = [c_text(&f.text), c_text(&f.hint)];
        let r = f.rect;
        let field = Field {
            id: f.id,
            place: [r.x, r.y, r.w, r.h].map(|v| v / factor),
            size: 16.0 / factor,
            text: texts[0].as_ptr(),
            hint: texts[1].as_ptr(),
            secret: f.secret,
            address: f.address,
            lines: f.lines,
        };
        Some((field, texts))
    });
    FIELD.with_borrow_mut(|kept| {
        *kept = field;
        kept.as_ref().map_or(null(), |f| &raw const f.0)
    })
}

#[unsafe(no_mangle)]
extern "C" fn br_listen(on: bool) {
    shell(|s| {
        s.ui.listen = on;
        s.news();
    });
}

type Each = unsafe extern "C" fn(*mut c_void, u64, f32, f32, f32, f32, *const c_char);

#[unsafe(no_mangle)]
unsafe extern "C" fn br_elements(to: *mut c_void, each: Each) {
    shell(|s| {
        let factor = factor(s);
        for e in s.ui.elements() {
            let r = e.rect;
            let [x, y, w, h] = [r.x, r.y, r.w, r.h].map(|v| v / factor);
            unsafe { each(to, e.id, x, y, w, h, c_text(&e.text).as_ptr()) };
        }
    });
}

#[unsafe(no_mangle)]
extern "C" fn br_activate(id: u64) {
    shell(|s| s.activate(id));
}

// --- What the app has the system do ---

/// Path of a font file and the font's number in it.
pub type Found = (String, u32);

fn name(font: FontRef) -> Option<String> {
    let names = font.localized_strings();
    Some(names.find_by_id(StringId::PostScript, None)?.to_string())
}

/// The best font of `family`, and one that has `with` when given.
pub fn find(family: &str, bold: bool, italic: bool, with: Option<char>) -> Option<Found> {
    let mut texts = [[0 as c_char; 1024]; 2];
    let [file, called] = &mut texts;
    let family = c_text(family);
    let with = with.map_or(0, u32::from);
    let found = unsafe {
        ios_font(
            family.as_ptr(),
            bold,
            italic,
            with,
            file.as_mut_ptr(),
            called.as_mut_ptr(),
            file.len(),
        )
    };
    if !found {
        return None;
    }
    let [file, called] = texts.map(|t| unsafe { rust_text(t.as_ptr()) });
    let data = crate::ui::text::map(&file)?;
    let fonts = (0..).map_while(|i| FontRef::from_index(data, i));
    let index = fonts.map(name).position(|n| n.as_ref() == Some(&called));
    Some((file, index.unwrap_or(0) as u32))
}

pub fn families() -> Vec<String> {
    let names = [
        "Charter",
        "Georgia",
        "Iowan Old Style",
        "Palatino",
        "Baskerville",
        "Avenir Next",
        "Helvetica Neue",
        "Menlo",
    ];
    names.map(String::from).to_vec()
}

#[derive(Default)]
pub struct Drawer {}

impl Drawer {
    pub fn draw(&mut self, wanted: Wanted) -> Option<Mask> {
        let f = wanted.face;
        let (file, name) = (c_text(&f.file), c_text(&name(f.font()).unwrap_or_default()));
        let glyph = Glyph {
            file: file.as_ptr(),
            name: name.as_ptr(),
            data: f.data.as_ptr(),
            length: f.data.len(),
            key: f.font().key.value(),
            weight: f.weight.unwrap_or(0.0),
            optical: wanted.points,
            size: wanted.size,
            shift: wanted.shift,
            id: wanted.id,
            embolden: f.embolden,
            slant: f.slant,
        };
        let mut drawn = Drawn::default();
        let bytes = unsafe { ios_glyph(&glyph, &mut drawn) };
        if bytes.is_null() {
            return None;
        }
        let (width, height) = (drawn.width as usize, drawn.height as usize);
        let size = width * height * if drawn.colored { 4 } else { 1 };
        let mut data = unsafe { std::slice::from_raw_parts(bytes, size) }.to_vec();
        unsafe { free(bytes.cast()) };
        if drawn.colored {
            // Colors come multiplied by their opacity.
            for pixel in data.as_chunks_mut::<4>().0 {
                let a = pixel[3].max(1) as u32;
                for c in &mut pixel[..3] {
                    *c = (*c as u32 * 255 / a).min(255) as u8;
                }
            }
        }
        Some(Mask {
            width,
            height,
            left: drawn.left,
            top: drawn.top,
            colored: drawn.colored,
            data,
        })
    }
}

pub fn send(request: &Request, t: &mut Transfer) -> Result<Result<(), Trouble>> {
    let text = |text: &str| CString::new(text).map_err(|_| anyhow!("invalid address"));
    let mut headers = format!("User-Agent: brenReader/{}\n", env!("CARGO_PKG_VERSION"));
    for (name, value) in request.headers {
        headers += &format!("{name}: {value}\n");
    }
    let (url, headers) = (text(request.url)?, text(&headers)?);
    let form = request.form.as_deref().map(text).transpose()?;
    let sent = Sent {
        url: url.as_ptr(),
        headers: headers.as_ptr(),
        form: form.as_ref().map_or(null(), |f| f.as_ptr()),
        follow: request.follow,
    };
    Ok(match unsafe { ios_send(&sent, (&raw mut *t).cast()) } {
        0 => Ok(()),
        -1001 => Err(Trouble::Late),
        -1007 => Err(Trouble::Circles),
        -1009 | -1006..=-1003 => Err(Trouble::NoConnection),
        -1200 => Err(Trouble::NotSecure),
        -1206..=-1201 => Err(Trouble::Certificate),
        _ => Err(Trouble::Other),
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn br_answer(
    to: *mut c_void,
    status: i32,
    url: *const c_char,
    headers: *const c_char,
) {
    let t = unsafe { &mut *(to as *mut Transfer) };
    t.status = status as u16;
    t.url = unsafe { rust_text(url) };
    t.headers.clear();
    for line in unsafe { rust_text(headers) }.lines() {
        t.header(line);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn br_body(to: *mut c_void, data: *const u8, length: usize) -> bool {
    let t = unsafe { &mut *(to as *mut Transfer) };
    t.body(unsafe { std::slice::from_raw_parts(data, length) })
}

// rusqlite calls these two, which the SQLite of iOS 15 does not have yet.

#[unsafe(no_mangle)]
unsafe extern "C" fn sqlite3_changes64(db: *mut rusqlite::ffi::sqlite3) -> i64 {
    unsafe { rusqlite::ffi::sqlite3_changes(db) }.into()
}

#[unsafe(no_mangle)]
extern "C" fn sqlite3_error_offset(_: *mut rusqlite::ffi::sqlite3) -> i32 {
    -1
}
