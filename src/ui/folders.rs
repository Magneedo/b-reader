//! Finding fonts on a Kobo, which nobody can be asked about: the person's own
//! come first, then those of the system.

use std::path::Path;
use std::sync::OnceLock;

use swash::{Attributes, FontRef, Stretch, StringId, Style, Weight};

use super::text::map;

/// A font file and the font's number in it.
pub type Found = (String, u32);

const FOLDERS: [&str; 3] = [
    "/mnt/onboard/fonts",
    "/usr/share/fonts",
    "/usr/local/Trolltech/QtEmbedded-4.6.2-arm/lib/fonts",
];

/// What stands behind the names every book uses, the best one first.
const USUAL: [(&str, &[&str]); 3] = [
    (
        "sans-serif",
        &["Noto Sans", "Atkinson Hyperlegible", "Avenir Next"],
    ),
    ("serif", &["Bitter", "Noto Serif", "Georgia"]),
    ("monospace", &["Noto Sans Mono", "Ubuntu Mono", "Courier"]),
];

struct File {
    path: String,
    index: u32,
    family: String,
    about: Attributes,
}

impl File {
    fn font(&self) -> Option<FontRef<'static>> {
        FontRef::from_index(map(&self.path)?, self.index as usize)
    }

    fn has(&self, c: char) -> bool {
        self.font().is_some_and(|f| f.charmap().map(c) != 0)
    }

    /// How far it is from what is wanted.
    fn off(&self, bold: bool, italic: bool) -> u32 {
        let wanted = if bold { 700 } else { 400 };
        let slanted = self.about.style() != Style::Normal;
        self.about.weight().0.abs_diff(wanted) as u32
            + 2000 * (slanted != italic) as u32
            + 1000 * (self.about.stretch() != Stretch::NORMAL) as u32
    }
}

fn look_in(folder: &Path, files: &mut Vec<File>) {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut paths: Vec<_> = entries.map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            look_in(&path, files);
            continue;
        }
        let kind = path.extension().unwrap_or_default().to_ascii_lowercase();
        if !["ttf", "otf", "ttc"].iter().any(|k| kind == *k) {
            continue;
        }
        let path = path.to_string_lossy().into_owned();
        let Some(data) = map(&path) else { continue };
        let count = swash::FontDataRef::new(data).map_or(0, |d| d.len());
        for index in 0..count {
            let Some(font) = FontRef::from_index(data, index) else {
                continue;
            };
            let names = font.localized_strings();
            let name = names.find_by_id(StringId::TypographicFamily, None);
            let name = name.or_else(|| names.find_by_id(StringId::Family, None));
            let Some(family) = name.map(|n| n.chars().collect()) else {
                continue;
            };
            files.push(File {
                path: path.clone(),
                index: index as u32,
                family,
                about: font.attributes(),
            });
        }
    }
}

fn files() -> &'static [File] {
    static FILES: OnceLock<Vec<File>> = OnceLock::new();
    FILES.get_or_init(|| {
        let mut files = vec![];
        // Elsewhere in tests.
        let root = std::env::var("KOBO_ROOT").unwrap_or_default();
        for folder in FOLDERS {
            look_in(Path::new(&format!("{root}{folder}")), &mut files);
        }
        files
    })
}

/// The best font of `family`, and one that has `with` when given.
pub fn find(family: &str, bold: bool, italic: bool, with: Option<char>) -> Option<Found> {
    let usual = USUAL.iter().find(|u| u.0 == family).map(|u| u.1);
    let names = usual.unwrap_or(std::slice::from_ref(&family));
    let place = |f: &File| {
        let name = |n: &&str| n.eq_ignore_ascii_case(&f.family);
        names.iter().position(name).unwrap_or(names.len())
    };
    // One that is not installed is told by the caller, except the usual ones.
    let mut all: Vec<_> = files()
        .iter()
        .map(|f| (place(f), f.off(bold, italic), f))
        .collect();
    all.sort_by_key(|f| (f.0, f.1));
    let found = all.iter().find(|f| with.is_none_or(|c| f.2.has(c)))?;
    Some((found.2.path.clone(), found.2.index))
}

/// Families installed that can write English.
pub fn families() -> Vec<String> {
    let mut names: Vec<_> = files()
        .iter()
        .filter(|f| f.about.weight() == Weight::NORMAL && f.has('a'))
        .map(|f| f.family.clone())
        .collect();
    names.sort();
    names.dedup();
    names
}
