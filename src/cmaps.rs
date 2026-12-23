//! The character maps PDFs in Chinese, Japanese and Korean refer to by name.
//! MuPDF's own copy takes four times the space; `scripts/pack-cmaps.py` made
//! this one from it.

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int};
use std::sync::Mutex;

use mupdf_sys::{fz_context, pdf_cmap, pdf_mrange, pdf_range, pdf_xrange};

static PACKED: &[u8] = include_bytes!("../assets/cmaps");

/// The numbers in an unpacked map.
struct Numbers(std::vec::IntoIter<u8>);

impl Numbers {
    fn next(&mut self) -> i64 {
        let (mut n, mut shift) = (0i64, 0);
        for byte in self.0.by_ref() {
            n |= ((byte & 127) as i64) << shift;
            shift += 7;
            if byte < 128 {
                break;
            }
        }
        if n & 1 == 1 { -(n >> 1) - 1 } else { n >> 1 }
    }

    fn column(&mut self, len: usize) -> Vec<i64> {
        (0..len).map(|_| self.next()).collect()
    }

    /// Ranges of codes, and what the first of each stands for.
    fn ranges<T>(&mut self, make: fn(u32, u32, u32) -> T) -> (c_int, *mut T) {
        let len = self.next() as usize;
        let (lows, sizes, outs) = (self.column(len), self.column(len), self.column(len));
        let (mut after, mut to) = (0, 0);
        let row = |((low, size), out): ((i64, i64), i64)| {
            let (low, out) = (after + low, to + out);
            (after, to) = (low + size + 1, out + size + 1);
            make(low as u32, (low + size) as u32, out as u32)
        };
        keep(lows.into_iter().zip(sizes).zip(outs).map(row).collect())
    }

    fn sums(&mut self) -> Vec<u32> {
        let len = self.next() as usize;
        let mut sum = 0;
        let differences = self.column(len).into_iter();
        let add = |n| {
            sum += n;
            sum as u32
        };
        differences.map(add).collect()
    }
}

/// Maps stay for good, as the ones in MuPDF do.
fn keep<T>(all: Vec<T>) -> (c_int, *mut T) {
    let all = Vec::leak(all);
    (all.len() as c_int, all.as_mut_ptr())
}

fn load(wanted: &[u8]) -> Option<pdf_cmap> {
    let mut rest = PACKED;
    let (parent, size, packed) = loop {
        let mut parts = rest.splitn(3, |b| *b == 0);
        let (name, parent) = (parts.next()?, parts.next()?);
        let (sizes, data) = parts.next()?.split_first_chunk::<8>()?;
        let size = |at: usize| u32::from_le_bytes([0, 1, 2, 3].map(|i| sizes[at + i])) as usize;
        let (packed, after) = data.split_at_checked(size(4))?;
        if name == wanted {
            break (parent, size(0), packed);
        }
        rest = after;
    };
    let mut n = Numbers(crate::zip::unpack(packed, size)?.into_iter());
    let mut map: pdf_cmap = unsafe { std::mem::zeroed() };
    map.storable.refs = -1; // never freed
    let copy = |to: &mut [c_char], from: &[u8]| {
        to.iter_mut().zip(from).for_each(|(t, f)| *t = *f as c_char);
    };
    copy(&mut map.cmap_name, wanted);
    copy(&mut map.usecmap_name, parent);
    map.wmode = n.next() as c_int;
    map.codespace_len = n.next() as c_int;
    for space in &mut map.codespace[..map.codespace_len as usize] {
        space.n = n.next() as c_int;
        (space.low, space.high) = (n.next() as u32, n.next() as u32);
    }
    (map.rlen, map.ranges) = n.ranges(|low, high, out| pdf_range {
        low: low as u16,
        high: high as u16,
        out: out as u16,
    });
    (map.xlen, map.xranges) = n.ranges(|low, high, out| pdf_xrange { low, high, out });
    let singles = n.sums().into_iter().zip(n.sums());
    (map.mlen, map.mranges) = keep(singles.map(|(low, out)| pdf_mrange { low, out }).collect());
    let len = n.next() as usize;
    (map.dlen, map.dict) = keep(n.column(len).into_iter().map(|n| n as c_int).collect());
    (map.rcap, map.xcap, map.mcap, map.dcap) = (map.rlen, map.xlen, map.mlen, map.dlen);
    Some(map)
}

struct Kept(*mut pdf_cmap);
unsafe impl Send for Kept {}

/// What MuPDF calls to find a map; its own function is a weak symbol, see
/// `cmaps.h`.
#[unsafe(no_mangle)]
unsafe extern "C" fn pdf_load_builtin_cmap(
    _: *mut fz_context,
    name: *const c_char,
) -> *mut pdf_cmap {
    static LOADED: Mutex<Option<HashMap<Vec<u8>, Kept>>> = Mutex::new(None);
    let name = unsafe { CStr::from_ptr(name) }.to_bytes();
    let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    let loaded = loaded.get_or_insert_default();
    if let Some(map) = loaded.get(name) {
        return map.0;
    }
    let Some(map) = load(name) else {
        return std::ptr::null_mut();
    };
    let map = Box::into_raw(Box::new(map));
    loaded.insert(name.to_vec(), Kept(map));
    map
}
