//! Requests through the system's libcurl, which is loaded on the first of
//! them, not at startup. On iOS URLSession does it.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_int, c_long, c_void};
use std::sync::OnceLock;

use anyhow::{Context, Result, anyhow};

use crate::net::{Request, Transfer, Trouble, library, symbol};

type Handle = *mut c_void;
type Write = extern "C" fn(*const u8, usize, usize, *mut c_void) -> usize;

struct Curl {
    init: unsafe extern "C" fn() -> Handle,
    reset: unsafe extern "C" fn(Handle),
    cleanup: unsafe extern "C" fn(Handle),
    setopt: unsafe extern "C" fn(Handle, c_int, ...) -> c_int,
    getinfo: unsafe extern "C" fn(Handle, c_int, ...) -> c_int,
    perform: unsafe extern "C" fn(Handle) -> c_int,
    append: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    free: unsafe extern "C" fn(*mut c_void),
}

fn curl() -> Result<&'static Curl> {
    static CURL: OnceLock<Option<Curl>> = OnceLock::new();
    CURL.get_or_init(|| unsafe {
        let l = library(&[c"libcurl.so.4", c"libcurl-gnutls.so.4"])?;
        let global: unsafe extern "C" fn(c_long) -> c_int = symbol(l, c"curl_global_init")?;
        global(3);
        Some(Curl {
            init: symbol(l, c"curl_easy_init")?,
            reset: symbol(l, c"curl_easy_reset")?,
            cleanup: symbol(l, c"curl_easy_cleanup")?,
            setopt: symbol(l, c"curl_easy_setopt")?,
            getinfo: symbol(l, c"curl_easy_getinfo")?,
            perform: symbol(l, c"curl_easy_perform")?,
            append: symbol(l, c"curl_slist_append")?,
            free: symbol(l, c"curl_slist_free_all")?,
        })
    })
    .as_ref()
    .context("libcurl is not installed")
}

/// One handle per worker thread keeps its connections open between requests.
struct Session(Handle);
impl Drop for Session {
    fn drop(&mut self) {
        if let Ok(c) = curl() {
            unsafe { (c.cleanup)(self.0) }
        }
    }
}
thread_local!(static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) });

extern "C" fn on_body(data: *const u8, size: usize, n: usize, to: *mut c_void) -> usize {
    let (t, len) = (unsafe { &mut *(to as *mut Transfer) }, size * n);
    match t.body(unsafe { std::slice::from_raw_parts(data, len) }) {
        true => len,
        false => usize::MAX,
    }
}

extern "C" fn on_header(data: *const u8, size: usize, n: usize, to: *mut c_void) -> usize {
    let (t, len) = (unsafe { &mut *(to as *mut Transfer) }, size * n);
    let line = String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(data, len) });
    if line.starts_with("HTTP/") {
        t.headers.clear(); // a redirect's headers are not the answer's
    } else {
        t.header(&line);
    }
    len
}

pub fn send(request: &Request, t: &mut Transfer) -> Result<Result<(), Trouble>> {
    const HTTP_AND_HTTPS: c_long = 3;
    let c = curl()?;
    let url = CString::new(request.url).map_err(|_| anyhow!("invalid address"))?;
    let handle = SESSION.with_borrow_mut(|s| {
        if s.is_none() {
            let h = unsafe { (c.init)() };
            *s = (!h.is_null()).then_some(Session(h));
        }
        s.as_ref().map(|s| s.0).context("request failed")
    })?;
    let mut list = std::ptr::null_mut();
    for (name, value) in request.headers {
        if let Ok(line) = CString::new(format!("{name}: {value}")) {
            list = unsafe { (c.append)(list, line.as_ptr()) };
        }
    }
    let to = &raw mut *t as *mut c_void;
    let agent = concat!("brenReader/", env!("CARGO_PKG_VERSION"), "\0");
    let code = unsafe {
        (c.reset)(handle);
        let long = |option: c_int, value: c_long| (c.setopt)(handle, option, value);
        let set = |option: c_int, value: *const c_void| (c.setopt)(handle, option, value);
        set(10002, url.as_ptr().cast()); // URL
        set(10018, agent.as_ptr().cast()); // USERAGENT
        set(10023, list); // HTTPHEADER
        set(10102, c"".as_ptr().cast()); // ACCEPT_ENCODING: all it can undo
        long(99, 1); // NOSIGNAL
        long(78, 15); // CONNECTTIMEOUT
        long(19, 1); // LOW_SPEED_LIMIT
        long(20, 30); // LOW_SPEED_TIME
        long(52, request.follow as c_long); // FOLLOWLOCATION
        long(68, 10); // MAXREDIRS
        long(181, HTTP_AND_HTTPS); // PROTOCOLS
        long(182, HTTP_AND_HTTPS); // REDIR_PROTOCOLS
        if let Some(form) = &request.form {
            long(60, form.len() as c_long); // POSTFIELDSIZE
            set(10015, form.as_ptr().cast()); // POSTFIELDS
        }
        (c.setopt)(handle, 20011, on_body as Write); // WRITEFUNCTION
        set(10001, to); // WRITEDATA
        (c.setopt)(handle, 20079, on_header as Write); // HEADERFUNCTION
        set(10029, to); // HEADERDATA
        let code = (c.perform)(handle);
        let (mut status, mut address): (c_long, *const c_char) = (0, std::ptr::null());
        (c.getinfo)(handle, 0x200002, &raw mut status); // RESPONSE_CODE
        (c.getinfo)(handle, 0x100001, &raw mut address); // EFFECTIVE_URL
        t.status = status as u16;
        if !address.is_null() {
            t.url = CStr::from_ptr(address).to_string_lossy().into_owned();
        }
        (c.free)(list);
        code
    };
    Ok(match code {
        0 => Ok(()),
        28 => Err(Trouble::Late),
        5..=7 | 52 | 55 | 56 => Err(Trouble::NoConnection),
        35 => Err(Trouble::NotSecure),
        60 => Err(Trouble::Certificate),
        47 => Err(Trouble::Circles),
        _ => Err(Trouble::Other),
    })
}
