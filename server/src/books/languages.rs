//! Languages by the three letters the library keeps (ISO 639-2, with "deu", not
//! "ger", for German).

/// Lines like "deu de German", by name; "-" where there are no two letters.
const LIST: &str = include_str!("languages.txt");
/// Codes made from English names, and those that count.
const OLD: [(&str, &str); 20] = [
    ("alb", "sqi"),
    ("arm", "hye"),
    ("baq", "eus"),
    ("bur", "mya"),
    ("chi", "zho"),
    ("cze", "ces"),
    ("dut", "nld"),
    ("fre", "fra"),
    ("geo", "kat"),
    ("ger", "deu"),
    ("gre", "ell"),
    ("ice", "isl"),
    ("mac", "mkd"),
    ("mao", "mri"),
    ("may", "msa"),
    ("per", "fas"),
    ("rum", "ron"),
    ("slo", "slk"),
    ("tib", "bod"),
    ("wel", "cym"),
];

/// Three letters, two letters, name.
pub fn all() -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    LIST.lines().map(|l| (&l[..3], l[4..6].trim_end_matches(['-', ' ']), l[6..].trim_start()))
}

/// "deu" → "German"; what nobody knows stays as it is.
pub fn name(code: &str) -> &str {
    all().find(|l| l.0 == code).map_or(code, |l| l.2)
}

/// "deu" → "de", or nothing.
pub fn two(code: &str) -> &'static str {
    all().find(|l| l.0 == code).map_or("", |l| l.1)
}

/// The code for a name or any code: "German", "de", "de-CH", "ger" → "deu".
pub fn code(text: &str) -> Option<&'static str> {
    let text = text.trim().to_lowercase();
    let short = text.split(['-', '_']).next().unwrap_or("");
    let short = OLD.iter().find(|o| o.0 == short).map_or(short, |o| o.1);
    all()
        .find(|l| l.0 == short || (!short.is_empty() && l.1 == short) || l.2.to_lowercase() == text)
        .map(|l| l.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes() {
        for text in ["German", " de", "de-CH", "ger", "DEU"] {
            assert_eq!(code(text), Some("deu"));
        }
        assert_eq!((code(""), code("-"), code("Klingonish")), (None, None, None));
        assert_eq!((name("grc"), two("grc"), two("eng"), name("???")), ("Greek, Ancient", "", "en", "???"));
        assert!(all().all(|l| l.0.len() == 3 && matches!(l.1.len(), 0 | 2) && !l.2.is_empty()));
    }
}
