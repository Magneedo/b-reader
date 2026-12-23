//! Finding font files with fontconfig. On iOS the system is asked instead.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::OnceLock;

use crate::net::{library, symbol};

/// A font file and the font's number in it.
pub type Found = (String, u32);

type Pattern = *mut c_void;

struct Fontconfig {
    create: unsafe extern "C" fn() -> Pattern,
    destroy: unsafe extern "C" fn(Pattern),
    add_text: unsafe extern "C" fn(Pattern, *const c_char, *const c_char) -> c_int,
    add_int: unsafe extern "C" fn(Pattern, *const c_char, c_int) -> c_int,
    add_chars: unsafe extern "C" fn(Pattern, *const c_char, *mut c_void) -> c_int,
    chars: unsafe extern "C" fn() -> *mut c_void,
    add_char: unsafe extern "C" fn(*mut c_void, u32) -> c_int,
    free_chars: unsafe extern "C" fn(*mut c_void),
    substitute: unsafe extern "C" fn(*mut c_void, Pattern, c_int) -> c_int,
    defaults: unsafe extern "C" fn(Pattern),
    find: unsafe extern "C" fn(*mut c_void, Pattern, *mut c_int) -> Pattern,
    text: unsafe extern "C" fn(Pattern, *const c_char, c_int, *mut *const c_char) -> c_int,
    int: unsafe extern "C" fn(Pattern, *const c_char, c_int, *mut c_int) -> c_int,
    parse: unsafe extern "C" fn(*const c_char) -> Pattern,
    objects: unsafe extern "C" fn(*const c_char, ...) -> *mut c_void,
    list: unsafe extern "C" fn(*mut c_void, Pattern, *mut c_void) -> *mut List,
    free_list: unsafe extern "C" fn(*mut List),
}

#[repr(C)]
struct List {
    len: c_int,
    room: c_int,
    fonts: *mut Pattern,
}

fn fontconfig() -> Option<&'static Fontconfig> {
    static LOADED: OnceLock<Option<Fontconfig>> = OnceLock::new();
    LOADED
        .get_or_init(|| unsafe {
            let l = library(&[c"libfontconfig.so.1"])?;
            Some(Fontconfig {
                create: symbol(l, c"FcPatternCreate")?,
                destroy: symbol(l, c"FcPatternDestroy")?,
                add_text: symbol(l, c"FcPatternAddString")?,
                add_int: symbol(l, c"FcPatternAddInteger")?,
                add_chars: symbol(l, c"FcPatternAddCharSet")?,
                chars: symbol(l, c"FcCharSetCreate")?,
                add_char: symbol(l, c"FcCharSetAddChar")?,
                free_chars: symbol(l, c"FcCharSetDestroy")?,
                substitute: symbol(l, c"FcConfigSubstitute")?,
                defaults: symbol(l, c"FcDefaultSubstitute")?,
                find: symbol(l, c"FcFontMatch")?,
                text: symbol(l, c"FcPatternGetString")?,
                int: symbol(l, c"FcPatternGetInteger")?,
                parse: symbol(l, c"FcNameParse")?,
                objects: symbol(l, c"FcObjectSetBuild")?,
                list: symbol(l, c"FcFontList")?,
                free_list: symbol(l, c"FcFontSetDestroy")?,
            })
        })
        .as_ref()
}

/// The best font of `family`, and one that has `with` when given.
pub fn find(family: &str, bold: bool, italic: bool, with: Option<char>) -> Option<Found> {
    let f = fontconfig()?;
    let family = CString::new(family).ok()?;
    unsafe {
        let p = (f.create)();
        (f.add_text)(p, c"family".as_ptr(), family.as_ptr());
        (f.add_int)(p, c"weight".as_ptr(), if bold { 200 } else { 80 });
        (f.add_int)(p, c"slant".as_ptr(), if italic { 100 } else { 0 });
        if let Some(c) = with {
            let set = (f.chars)();
            (f.add_char)(set, c as u32);
            (f.add_chars)(p, c"charset".as_ptr(), set);
            (f.free_chars)(set);
        }
        (f.substitute)(std::ptr::null_mut(), p, 0);
        (f.defaults)(p);
        let mut result = 0;
        let found = (f.find)(std::ptr::null_mut(), p, &mut result);
        (f.destroy)(p);
        if found.is_null() {
            return None;
        }
        let (mut file, mut index) = (std::ptr::null(), 0);
        let ok = (f.text)(found, c"file".as_ptr(), 0, &mut file) == 0;
        (f.int)(found, c"index".as_ptr(), 0, &mut index);
        let file = ok.then(|| CStr::from_ptr(file).to_string_lossy().into_owned());
        (f.destroy)(found);
        // The upper half numbers a variable font's preset, which we set ourselves.
        Some((file?, index as u32 & 0xffff))
    }
}

/// Families installed that can write English.
pub fn families() -> Vec<String> {
    let Some(f) = fontconfig() else {
        return vec![];
    };
    let mut names = vec![];
    unsafe {
        let p = (f.parse)(c":lang=en".as_ptr());
        let objects = (f.objects)(c"family".as_ptr(), std::ptr::null::<c_char>());
        let list = (f.list)(std::ptr::null_mut(), p, objects);
        (f.destroy)(p);
        if list.is_null() {
            return names;
        }
        for i in 0..(*list).len as usize {
            let mut name = std::ptr::null();
            if (f.text)(*(*list).fonts.add(i), c"family".as_ptr(), 0, &mut name) == 0 {
                names.push(CStr::from_ptr(name).to_string_lossy().into_owned());
            }
        }
        (f.free_list)(list);
    }
    names.sort();
    names.dedup();
    names
}
