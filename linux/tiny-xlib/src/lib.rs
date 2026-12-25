//! The one function softbuffer needs from the tiny-xlib crate. The original
//! loads the X11 libraries before `main`, on Wayland as well, which costs a
//! fifth of brenReader's start.

use std::ffi::{c_char, c_int, c_void};

unsafe extern "C" {
    fn dlopen(name: *const c_char, how: c_int) -> *mut c_void;
    fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
}

pub struct Display(*mut c_void);

impl Display {
    /// # Safety
    /// `display` is an open Xlib display.
    pub unsafe fn from_ptr(display: *mut c_void) -> Display {
        Display(display)
    }

    pub fn as_raw_xcb_connection(&self) -> *mut c_void {
        const NOW: c_int = 2;
        unsafe {
            let library = dlopen(c"libX11-xcb.so.1".as_ptr(), NOW);
            let get = dlsym(library, c"XGetXCBConnection".as_ptr());
            // Winit opened the window with it.
            assert!(!get.is_null(), "libX11-xcb is not installed");
            let get: extern "C" fn(*mut c_void) -> *mut c_void = std::mem::transmute(get);
            get(self.0)
        }
    }
}
