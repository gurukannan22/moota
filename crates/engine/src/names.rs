//! Turns phone paths into paths that Windows and Mac both accept.
//!
//! The same rules apply on every computer, so a backup folder can move between them.

use std::collections::HashSet;
use std::fmt::Write;

const MAX_PART_BYTES: usize = 240;
const MAX_EXT_BYTES: usize = 20;

const RESERVED: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Shows a phone path as text. Bytes that are not valid text become `%XX`.
pub fn as_text(path: &[u8]) -> String {
    let mut text = String::new();
    for chunk in path.utf8_chunks() {
        text.push_str(chunk.valid());
        for b in chunk.invalid() {
            let _ = write!(text, "%{b:02X}");
        }
    }
    text
}

fn safe_part(part: &str) -> String {
    let mut safe = String::new();
    let last = part.chars().count().saturating_sub(1);
    let stem = part
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_lowercase();
    let reserved = RESERVED.contains(&stem.as_str());
    for (i, c) in part.chars().enumerate() {
        let forbidden =
            c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '\\' | '|' | '?' | '*');
        let bad_end = i == last && matches!(c, '.' | ' ');
        if forbidden || bad_end || (reserved && i == 0) {
            let mut bytes = [0u8; 4];
            for b in c.encode_utf8(&mut bytes).bytes() {
                let _ = write!(safe, "%{b:02X}");
            }
        } else {
            safe.push(c);
        }
    }
    shorten_part(&safe)
}

/// Keeps each path component within 240 bytes after escaping so filesystems accept it,
/// leaving room for `Taken::claim` suffixes.
fn shorten_part(escaped: &str) -> String {
    if escaped.len() <= MAX_PART_BYTES {
        return escaped.to_string();
    }
    let (stem, ext) = match escaped.rfind('.') {
        Some(dot) if dot > 0 && escaped.len() - dot - 1 <= MAX_EXT_BYTES => escaped.split_at(dot),
        _ => (escaped, ""),
    };
    let budget = MAX_PART_BYTES - ext.len();
    let mut end = budget.min(stem.len());
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    let bytes = stem.as_bytes();
    if end >= 1 && bytes[end - 1] == b'%' {
        end -= 1;
    } else if end >= 2 && bytes[end - 2] == b'%' && bytes[end - 1].is_ascii_hexdigit() {
        end -= 2;
    }
    let trimmed = if ext.is_empty() {
        let t = stem[..end].trim_end_matches(['.', ' ']);
        if t.is_empty() {
            "_"
        } else {
            t
        }
    } else {
        &stem[..end]
    };
    format!("{trimmed}{ext}")
}

/// The path inside the backup folder, with `/` between parts.
pub fn local_path(relative: &str) -> String {
    relative
        .split('/')
        .filter(|p| !p.is_empty())
        .map(safe_part)
        .collect::<Vec<_>>()
        .join("/")
}

/// Remembers which local paths are taken. Windows and Mac normally treat `A.jpg` and
/// `a.jpg` as one file, so two such phone files need different names here.
#[derive(Default)]
pub struct Taken(HashSet<String>);

impl Taken {
    pub fn add(&mut self, path: &str) {
        self.0.insert(path.to_lowercase());
    }

    pub fn claim(&mut self, wanted: &str) -> String {
        let mut path = wanted.to_string();
        let mut n = 2;
        while !self.0.insert(path.to_lowercase()) {
            let (folder, file) = wanted
                .rsplit_once('/')
                .map_or(("", wanted), |(d, f)| (d, f));
            let (stem, ext) = match file.rfind('.') {
                Some(dot) if dot > 0 => file.split_at(dot),
                _ => (file, ""),
            };
            let slash = if folder.is_empty() { "" } else { "/" };
            path = format!("{folder}{slash}{stem} ({n}){ext}");
            n += 1;
        }
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_what_windows_refuses() {
        assert_eq!(local_path("a/12:30?.txt"), "a/12%3A30%3F.txt");
        assert_eq!(local_path("notes./x "), "notes%2E/x%20");
        assert_eq!(local_path("con.txt"), "%63on.txt");
        assert_eq!(local_path("console.txt"), "console.txt");
        assert_eq!(local_path("../../etc/x"), ".%2E/.%2E/etc/x");
        assert_eq!(local_path("ப/é 😀.jpg"), "ப/é 😀.jpg");
    }

    #[test]
    fn keeps_names_apart_when_only_case_differs() {
        let mut taken = Taken::default();
        assert_eq!(taken.claim("d/A.jpg"), "d/A.jpg");
        assert_eq!(taken.claim("d/a.jpg"), "d/a (2).jpg");
        assert_eq!(taken.claim("d/a.JPG"), "d/a (3).JPG");
    }

    #[test]
    fn shows_broken_text() {
        assert_eq!(as_text(b"a\xffb"), "a%FFb");
    }

    #[test]
    fn shortens_long_parts_without_breaking_escapes_or_chars() {
        let exact = format!("{}.txt", "a".repeat(236));
        assert_eq!(exact.len(), 240);
        assert_eq!(local_path(&exact), exact);

        let long_ascii = format!("{}.jpg", "a".repeat(260));
        let short_ascii = local_path(&long_ascii);
        assert_eq!(short_ascii.len(), 240);
        assert!(short_ascii.ends_with(".jpg"));

        let long_ext = format!("x.{}", "e".repeat(250));
        let short_ext = local_path(&long_ext);
        assert_eq!(short_ext.len(), 240);
        assert_eq!(short_ext, long_ext[..240]);

        let long_tamil = format!("{}.jpg", "ப".repeat(100));
        let short_tamil = local_path(&long_tamil);
        assert!(short_tamil.len() <= 240);
        assert!(short_tamil.ends_with(".jpg"));
        assert!(short_tamil.starts_with('ப'));

        let long_emoji = format!("x{}.png", "😀".repeat(70));
        let short_emoji = local_path(&long_emoji);
        assert!(short_emoji.len() <= 240);
        assert!(short_emoji.ends_with(".png"));

        for prefix in ["", "a", "aa"] {
            let name = format!("{prefix}{}.txt", "?".repeat(100));
            let short = local_path(&name);
            assert!(short.len() <= 240);
            assert!(short.ends_with(".txt"));
            let stem = short.strip_suffix(".txt").unwrap();
            assert_eq!((stem.len() - prefix.len()) % 3, 0);
            assert!(!stem.ends_with('%'));
        }

        let trailing_spaces = format!("{}{}", "a".repeat(238), " ".repeat(20));
        let short_spaces = local_path(&trailing_spaces);
        assert_eq!(short_spaces, "a".repeat(238));

        let trailing_dots_long_ext =
            format!("{} {}.{}", "a".repeat(238), ".".repeat(5), "e".repeat(25));
        let short_trailing = local_path(&trailing_dots_long_ext);
        assert!(short_trailing.len() <= 240);
        assert!(!short_trailing.ends_with(['.', ' ']));
    }
}
