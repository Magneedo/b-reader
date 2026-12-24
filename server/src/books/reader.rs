//! Reading in the browser.

/// How the browser shows a kind of file, if it can.
pub fn readable(kind: &str) -> Option<&'static str> {
    Some(match kind.to_ascii_lowercase().as_str() {
        "epub" | "kepub" => "book",
        "pdf" => "pdf",
        "txt" => "text",
        "cbz" | "cbt" => "comic",
        "mp3" | "m4a" | "m4b" | "mp4" | "ogg" | "opus" | "flac" | "wav" => "audio",
        _ => return None,
    })
}
