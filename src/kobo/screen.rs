//! The e-ink screen of a Kobo with a MediaTek chip: a picture in memory, and
//! orders to the controller which part of it to show, and how.

use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;

use anyhow::{Context, Result, bail};
use brenreader::ui::draw::Area;
use libc::{c_ulong, c_void};

use super::{path, trace};

/// What the picture looks like. The rest of it is the driver's.
#[repr(C)]
struct Var {
    size: [u32; 2],
    room: [u32; 2],
    offset: [u32; 2],
    bits: u32,
    grey: u32,
    /// Where red begins in a pixel.
    red: u32,
    rest: [u32; 25],
    rotate: u32,
    more: [u32; 5],
}

#[repr(C)]
struct Fix {
    name: [u8; 16],
    start: c_ulong,
    length: u32,
    kind: [u32; 3],
    steps: [u16; 4],
    /// Bytes from one row to the next.
    row: u32,
    io: c_ulong,
    more: [u32; 4],
}

#[repr(C)]
struct Update {
    top: u32,
    left: u32,
    width: u32,
    height: u32,
    wave: u32,
    full: u32,
    marker: u32,
    flags: u32,
    dither: i32,
}

const GET_VAR: u32 = 0x4600;
const SET_VAR: u32 = 0x4601;
const GET_FIX: u32 = 0x4602;
const SEND: u32 = 0x4024_462e;
const WAIT_DONE: u32 = 0xc008_462f;
/// Until the controller has read the picture.
const WAIT_READ: u32 = 0x4004_4637;
const SET_REST: u32 = 0x4004_4630;
/// After how many milliseconds without an order the controller rests. Waking it
/// takes 45, being awake 65 mA: pages turned quickly find it awake.
const REST: i32 = 3000;
const CONTROLLER: &str = "/proc/hwtcon/cmd";

/// How the ink is moved.
#[derive(Clone, Copy, PartialEq, Debug)]
#[repr(u32)]
pub enum Wave {
    /// To black or white, from anything.
    Du = 1,
    /// 16 greys with a flash that cleans.
    Gc16 = 2,
    /// 16 greys on white, without a flash.
    Gl16 = 3,
    /// The same, and it cleans around the letters.
    Glr16 = 4,
    /// Between black and white only; the fastest.
    A2 = 6,
    /// Color, with a flash.
    Gcc16 = 10,
    /// Text with a little color, without one.
    Glrc16 = 11,
}

/// What a new picture is.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    /// Another page.
    Page,
    /// Some part of the interface.
    Part,
    /// One of many, to be gone at once.
    Quick,
    /// All of it, without a trace of what was there.
    Clean,
}

/// What there is in a picture.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Ink {
    grey: bool,
    /// Pixels that are neither black, white nor grey.
    colored: usize,
    all: usize,
}

impl Ink {
    fn is_picture(&self) -> bool {
        self.colored * 20 > self.all
    }
}

/// The way to show something, and whether all of its pixels are driven.
fn wave(kind: Kind, ink: Ink) -> (Wave, bool) {
    match kind {
        Kind::Quick => (Wave::A2, false),
        Kind::Clean if ink.colored > 0 => (Wave::Gcc16, true),
        Kind::Clean => (Wave::Gc16, true),
        // These only work with all pixels.
        Kind::Page if ink.is_picture() => (Wave::Gcc16, true),
        _ if ink.colored > 0 => (Wave::Glrc16, true),
        Kind::Page => (Wave::Glr16, true),
        Kind::Part if ink.grey => (Wave::Gl16, false),
        Kind::Part => (Wave::Du, false),
    }
}

/// Difference between two parts of a color that nobody sees; scans of black
/// and white pages have some.
const FAINT: u8 = 12;

/// Copies a row and tells what is in it.
fn copy(from: &[u32], to: &mut [u32], swap: bool, ink: &mut Ink) {
    let (mut grey, mut colored) = (0, 0);
    // In pieces that can be counted in a byte: that is what the processor does
    // for many pixels at once.
    for piece in from.chunks(128) {
        let mut count = 0u8;
        for p in piece {
            let [b, g, r, _] = p.to_le_bytes();
            let far = r.abs_diff(g).max(g.abs_diff(b));
            count += (far > FAINT) as u8;
            // 0 and 255 are what one more makes 1 and 0.
            grey |= b.wrapping_add(1) & 0xfe;
        }
        colored += count as usize;
    }
    to[..from.len()].copy_from_slice(from);
    if swap {
        for p in to {
            *p = *p & 0xff00_ff00 | (*p & 0xff) << 16 | (*p >> 16) & 0xff;
        }
    }
    ink.grey |= grey != 0;
    ink.colored += colored;
    ink.all += from.len();
}

fn ask<T>(screen: &File, what: u32, about: &mut T) -> bool {
    unsafe { libc::ioctl(screen.as_raw_fd(), what as _, about as *mut T) == 0 }
}

/// The picture in memory, from which the controller takes what it shows.
struct Picture {
    memory: *mut u32,
    /// Pixels that the memory holds.
    length: usize,
    /// Pixels from one row to the next.
    stride: usize,
    swap: bool,
    width: usize,
    height: usize,
}

impl Picture {
    /// Has it lie another way in the screen.
    fn new(screen: &File, rotation: u8) -> Result<Picture> {
        // A file in the place of a screen, for tests.
        let (width, height) = match rotation % 2 {
            1 => SIZE,
            _ => (SIZE.1, SIZE.0),
        };
        let mut new = Picture {
            memory: std::ptr::null_mut(),
            length: SIZE.0 * SIZE.1,
            stride: width,
            swap: false,
            width,
            height,
        };
        let mut var: Var = unsafe { std::mem::zeroed() };
        let mut fix: Fix = unsafe { std::mem::zeroed() };
        if ask(screen, GET_VAR, &mut var) {
            (var.rotate, var.bits, var.grey, var.offset) = (rotation as u32, 32, 0, [0, 0]);
            if !ask(screen, SET_VAR, &mut var)
                || !ask(screen, GET_VAR, &mut var)
                || !ask(screen, GET_FIX, &mut fix)
            {
                bail!("the screen does not turn");
            }
            if var.bits != 32 {
                bail!("the screen has {} bits to a pixel", var.bits);
            }
            (new.width, new.height) = (var.size[0] as usize, var.size[1] as usize);
            new.stride = fix.row as usize / 4;
            new.length = new.stride * new.height;
            new.swap = var.red == 0;
            if new.stride < new.width || new.length == 0 || new.length > fix.length as usize / 4 {
                bail!("the memory of the screen is too small");
            }
        }
        let memory = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                new.length * 4,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                screen.as_raw_fd(),
                0,
            )
        };
        if memory == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error()).context("no memory of the screen");
        }
        new.memory = memory.cast();
        Ok(new)
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        if !self.memory.is_null() {
            unsafe { libc::munmap(self.memory.cast::<c_void>(), self.length * 4) };
        }
    }
}

pub struct Screen {
    file: File,
    picture: Picture,
    pub width: usize,
    pub height: usize,
    /// As the driver counts: 1 is upright, buttons at the right; from there
    /// on 0, 3 and 2.
    pub rotation: u8,
    marker: u32,
    /// Pages since the last flash.
    pages: u32,
    /// How many there may be.
    pub most: u32,
    /// The page that lies in the picture and is not shown yet: where its
    /// pixels come from, and what is in it.
    laid: Option<(*const u32, Ink)>,
}

/// Upright.
const SIZE: (usize, usize) = (1264, 1680);

impl Screen {
    pub fn open() -> Result<Screen> {
        let name = path("/dev/fb0");
        let file = OpenOptions::new().read(true).write(true).open(&name);
        let file = file.with_context(|| name)?;
        let picture = Picture::new(&file, 1)?;
        ask(&file, SET_REST, &mut { REST });
        Ok(Screen {
            width: picture.width,
            height: picture.height,
            file,
            picture,
            rotation: 1,
            marker: 0,
            pages: 0,
            most: 12,
            laid: None,
        })
    }

    /// Has the picture lie another way in the screen; as before when that does
    /// not work.
    pub fn turn(&mut self, rotation: u8) -> Result<()> {
        self.laid = None;
        match Picture::new(&self.file, rotation) {
            Ok(new) => {
                (self.width, self.height) = (new.width, new.height);
                (self.picture, self.rotation) = (new, rotation);
                Ok(())
            }
            Err(e) => {
                // The driver may have turned already.
                if let Ok(old) = Picture::new(&self.file, self.rotation) {
                    self.picture = old;
                }
                Err(e)
            }
        }
    }

    /// Puts a part of `page` where the controller takes it from.
    fn put(&mut self, page: &[u32], area: Area) -> Ink {
        self.laid = None;
        // It may still read what it was told to show last.
        if self.marker != 0 {
            ask(&self.file, WAIT_READ, &mut self.marker.clone());
        }
        let to = &self.picture;
        let all = unsafe { std::slice::from_raw_parts_mut(to.memory, to.length) };
        let mut ink = Ink::default();
        let across = area.x0 as usize..area.x1 as usize;
        for y in area.y0 as usize..area.y1 as usize {
            let source = &page[y * to.width..][across.clone()];
            let target = &mut all[y * to.stride..][across.clone()];
            copy(source, target, to.swap, &mut ink);
        }
        ink
    }

    /// Shows a part of `page`, which is as large as the screen.
    pub fn show(&mut self, page: &[u32], area: Area, mut kind: Kind) {
        let whole = self.whole();
        let area = Area {
            x0: area.x0.max(0),
            y0: area.y0.max(0),
            x1: area.x1.min(whole.x1),
            y1: area.y1.min(whole.y1),
        };
        if area.is_empty() {
            return;
        }
        if kind == Kind::Page {
            self.pages += 1;
            if self.pages >= self.most {
                kind = Kind::Clean;
            }
        }
        let start = std::time::Instant::now();
        let laid = self.laid.take().filter(|laid| laid.0 == page.as_ptr());
        let ink = match laid {
            Some((_, ink)) => ink,
            None => self.put(page, area),
        };
        let copied = start.elapsed().as_secs_f64() * 1e3;
        trace(|| format!("copied in {copied:.1} ms"));
        let (wave, full) = wave(kind, ink);
        if full && matches!(wave, Wave::Gc16 | Wave::Gcc16) && area == whole {
            self.pages = 0;
        }
        self.send(area, wave, full);
    }

    /// Has a page ready that is not to be seen yet.
    pub fn hide(&mut self, page: &[u32]) {
        self.wait();
        self.put(page, self.whole());
    }

    /// Wakes the controller before it is clear what to show.
    pub fn rouse(&self) {
        let _ = std::fs::write(path(CONTROLLER), "fiti_power 1");
    }

    /// Has the page that is wanted next lie in the picture: then only the
    /// order to show it is left. It has to stay as it is until then.
    pub fn lay(&mut self, page: &[u32]) {
        let ink = self.put(page, self.whole());
        self.laid = Some((page.as_ptr(), ink));
    }

    /// Shows the page that was hidden.
    pub fn uncover(&mut self, colored: bool) {
        let wave = if colored { Wave::Gcc16 } else { Wave::Gc16 };
        self.pages = 0;
        self.send(self.whole(), wave, true);
    }

    pub fn whole(&self) -> Area {
        Area {
            x0: 0,
            y0: 0,
            x1: self.width as i32,
            y1: self.height as i32,
        }
    }

    pub fn send(&mut self, area: Area, wave: Wave, full: bool) {
        self.marker = self.marker.wrapping_add(1).max(1);
        let mut update = Update {
            top: area.y0 as u32,
            left: area.x0 as u32,
            width: (area.x1 - area.x0) as u32,
            height: (area.y1 - area.y0) as u32,
            wave: wave as u32,
            full: full as u32,
            marker: self.marker,
            flags: 0,
            dither: 0,
        };
        if matches!(wave, Wave::A2 | Wave::Du) {
            // Greys become dots; two tones would lose thin lines.
            (update.flags, update.dither) = (1, 0x302);
        }
        let sent = ask(&self.file, SEND, &mut update);
        trace(|| {
            let Update {
                left,
                top,
                width,
                height,
                ..
            } = update;
            let how = if full { "full" } else { "part" };
            let sent = if sent { "" } else { ", refused" };
            format!("show {width}x{height} at {left},{top}: {wave:?} {how}{sent}")
        });
    }

    /// Until the last picture is there.
    pub fn wait(&self) {
        ask(&self.file, WAIT_DONE, &mut [self.marker, 0]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ink(pixels: &[u32]) -> Ink {
        let mut ink = Ink::default();
        copy(pixels, &mut vec![0; pixels.len()], false, &mut ink);
        ink
    }

    #[test]
    fn tells_ink_apart() {
        let (black, white) = (0xff000000, 0xffffffff);
        assert!(!ink(&[black, white]).grey);
        assert!(ink(&[black, white, 0xff777777]).grey);
        assert_eq!(ink(&[0xff808488, black]).colored, 0);
        assert_eq!(ink(&[0xffff0000, 0xff0000ff, white]).colored, 2);
        let page = [white; 100];
        assert_eq!(wave(Kind::Page, ink(&page)), (Wave::Glr16, true));
        assert_eq!(wave(Kind::Part, ink(&page)), (Wave::Du, false));
    }

    #[test]
    fn swaps_red_and_blue() {
        let mut to = [0; 2];
        copy(
            &[0xff112233, 0xffaabbcc],
            &mut to,
            true,
            &mut Ink::default(),
        );
        assert_eq!(to, [0xff332211, 0xffccbbaa]);
    }
}
