//! Old character sets, with the tables of the C library.

use std::ffi::CString;

use crate::dom;

/// Text in the named character set, or in the one it names itself or looks
/// like.
pub fn decode(data: &[u8], charset: Option<&str>) -> String {
    let (data, charset) = match data {
        [0xef, 0xbb, 0xbf, rest @ ..] => (rest, Some("utf-8")),
        [0xfe, 0xff, rest @ ..] => (rest, Some("utf-16be")),
        [0xff, 0xfe, rest @ ..] => (rest, Some("utf-16le")),
        _ => (data, charset),
    };
    let named = charset.map(str::to_string).or_else(|| own(data));
    let name = named.as_deref().unwrap_or("utf-8").trim().to_ascii_lowercase();
    // Much that calls itself something else is UTF-8 by now, and the other way
    // round.
    if !name.starts_with("utf-16")
        && !name.starts_with("iso-2022")
        && let Ok(text) = std::str::from_utf8(data)
    {
        return text.to_string();
    }
    match name.as_str() {
        "utf-8" | "utf8" if charset.is_some() => match own(data).map(|o| o.to_ascii_lowercase()) {
            // The server is wrong, and the text itself knows better.
            Some(own) if !own.starts_with("utf") => decode(data, Some(&own)),
            _ => String::from_utf8_lossy(data).into_owned(),
        },
        "utf-8" | "utf8" | "us-ascii" | "ascii" | "iso-8859-1" | "latin1" | "windows-1252" | "cp1252" => {
            windows(data)
        }
        "gb2312" | "gbk" | "x-gbk" => convert(data, "GB18030"),
        "ks_c_5601-1987" | "euc-kr" => convert(data, "CP949"),
        "shift_jis" | "x-sjis" | "shift-jis" => convert(data, "CP932"),
        other => convert(data, other),
    }
}

/// The character set a page or feed names in its first lines.
fn own(data: &[u8]) -> Option<String> {
    let start = String::from_utf8_lossy(&data[..data.len().min(2048)]);
    let from = match start.strip_prefix("<?xml") {
        Some(xml) => xml[..xml.find("?>")?].split_once("encoding=")?.1.to_string(),
        None => start.split_once("charset=")?.1.to_string(),
    };
    let from = from.trim_start_matches(['"', '\'', ' ']);
    let odd = |c: char| !c.is_ascii_alphanumeric() && !"-_:.".contains(c);
    Some(from[..from.find(odd)?].to_string()).filter(|n| !n.is_empty())
}

fn windows(data: &[u8]) -> String {
    let letter = |b: &u8| match b {
        128..160 => dom::WINDOWS[*b as usize - 128],
        b => *b as char,
    };
    data.iter().map(letter).collect()
}

fn convert(data: &[u8], charset: &str) -> String {
    let Ok(name) = CString::new(charset) else {
        return windows(data);
    };
    let to = c"UTF-8".as_ptr();
    let state = unsafe { libc::iconv_open(to, name.as_ptr()) };
    if state as isize == -1 {
        return windows(data);
    }
    let mut out: Vec<u8> = Vec::with_capacity(data.len() * 2 + 16);
    let (mut from, mut left) = (data.as_ptr() as *mut libc::c_char, data.len());
    while left > 0 {
        let mut buffer = [0u8; 4096];
        let (mut at, mut space) = (buffer.as_mut_ptr().cast(), buffer.len());
        let done = unsafe { libc::iconv(state, &mut from, &mut left, &mut at, &mut space) };
        let full = space < 8;
        out.extend_from_slice(&buffer[..buffer.len() - space]);
        // A byte that means nothing there.
        if done == usize::MAX && left > 0 && !full {
            out.extend("\u{fffd}".bytes());
            from = unsafe { from.add(1) };
            left -= 1;
        }
    }
    unsafe { libc::iconv_close(state) };
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::decode;

    #[test]
    fn charsets() {
        assert_eq!(decode("naïve".as_bytes(), Some("iso-8859-1")), "naïve");
        assert_eq!(decode(b"na\xefve \x93x\x94", Some("iso-8859-1")), "naïve “x”");
        assert_eq!(decode(b"\xcf\xf0\xe8\xe2\xe5\xf2", Some("windows-1251")), "Привет");
        assert_eq!(decode(b"\xc4\xe3\xba\xc3", Some("gb2312")), "你好");
        assert_eq!(decode(b"\x82\xb1\x82\xf1", Some("Shift_JIS")), "こん");
        assert_eq!(decode(b"\x1b$B$3$s\x1b(B", Some("iso-2022-jp")), "こん");
        assert_eq!(decode(b"\xbe\xc8\xb3\xe7", Some("euc-kr")), "안녕");
        let xml = b"<?xml version='1.0' encoding='iso-8859-2'?>\xb1";
        assert!(decode(xml, None).ends_with('ą'));
        assert_eq!(decode(b"\xff\xfeh\0i\0", None), "hi");
        assert_eq!(decode(b"a\xffb", Some("utf-8")), "a\u{fffd}b");
    }
}
