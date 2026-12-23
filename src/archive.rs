//! RAR, 7z and tar archives, through the system's libarchive.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::OnceLock;

use anyhow::{Context, Result, bail};

use crate::net::{library, symbol};

type Handle = *mut c_void;

struct Library {
    new: unsafe extern "C" fn() -> Handle,
    filters: unsafe extern "C" fn(Handle) -> c_int,
    formats: unsafe extern "C" fn(Handle) -> c_int,
    open: unsafe extern "C" fn(Handle, *const c_char, usize) -> c_int,
    next: unsafe extern "C" fn(Handle, *mut Handle) -> c_int,
    name: unsafe extern "C" fn(Handle) -> *const c_char,
    name_utf8: unsafe extern "C" fn(Handle) -> *const c_char,
    read: unsafe extern "C" fn(Handle, *mut u8, usize) -> isize,
    error: unsafe extern "C" fn(Handle) -> *const c_char,
    free: unsafe extern "C" fn(Handle) -> c_int,
}

fn load() -> Result<&'static Library> {
    static LIBRARY: OnceLock<Option<Library>> = OnceLock::new();
    LIBRARY
        .get_or_init(|| unsafe {
            let l = library(&[c"libarchive.so.13", c"/usr/lib/libarchive.2.dylib"])?;
            Some(Library {
                new: symbol(l, c"archive_read_new")?,
                filters: symbol(l, c"archive_read_support_filter_all")?,
                formats: symbol(l, c"archive_read_support_format_all")?,
                open: symbol(l, c"archive_read_open_filename")?,
                next: symbol(l, c"archive_read_next_header")?,
                name: symbol(l, c"archive_entry_pathname")?,
                name_utf8: symbol(l, c"archive_entry_pathname_utf8")?,
                read: symbol(l, c"archive_read_data")?,
                error: symbol(l, c"archive_error_string")?,
                free: symbol(l, c"archive_read_free")?,
            })
        })
        .as_ref()
        .context("libarchive is needed for this kind of comic, and is not installed")
}

struct Reader(&'static Library, Handle);
impl Drop for Reader {
    fn drop(&mut self) {
        unsafe { (self.0.free)(self.1) };
    }
}

impl Reader {
    fn failed(&self) -> anyhow::Error {
        let text = unsafe { (self.0.error)(self.1) };
        if text.is_null() {
            return anyhow::anyhow!("the archive cannot be read");
        }
        let text = unsafe { CStr::from_ptr(text) }.to_string_lossy();
        anyhow::anyhow!("the archive cannot be read: {text}")
    }
}

/// Calls `each` with the name of every entry and a reader for its data,
/// which fills the buffer it is given and returns 0 at the end.
pub fn entries(
    path: &Path,
    mut each: impl FnMut(&str, &mut dyn FnMut(&mut [u8]) -> Result<usize>) -> Result<()>,
) -> Result<()> {
    const OK: c_int = 0;
    const END: c_int = 1;
    const WARN: c_int = -20;
    let l = load()?;
    let reader = Reader(l, unsafe { (l.new)() });
    let a = reader.1;
    if a.is_null() {
        bail!("the archive cannot be read");
    }
    let file = CString::new(path.as_os_str().as_bytes())?;
    unsafe {
        (l.filters)(a);
        (l.formats)(a);
        if (l.open)(a, file.as_ptr(), 128 << 10) != OK {
            return Err(reader.failed());
        }
    }
    loop {
        let mut entry = std::ptr::null_mut();
        match unsafe { (l.next)(a, &mut entry) } {
            END => return Ok(()),
            OK | WARN => {}
            _ => return Err(reader.failed()),
        }
        let name = unsafe {
            let utf8 = (l.name_utf8)(entry);
            let name = if utf8.is_null() {
                (l.name)(entry)
            } else {
                utf8
            };
            if name.is_null() {
                continue;
            }
            CStr::from_ptr(name).to_string_lossy().replace('\\', "/")
        };
        each(&name, &mut |buffer| {
            let n = unsafe { (l.read)(a, buffer.as_mut_ptr(), buffer.len()) };
            usize::try_from(n).map_err(|_| reader.failed())
        })?;
    }
}
