//! Sorts phone files into plain categories so the backup can show and pick them by kind.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Photos,
    Videos,
    Music,
    Documents,
    Chats,
    Other,
}

impl Kind {
    pub const ALL: [Kind; 6] = [
        Kind::Photos,
        Kind::Videos,
        Kind::Music,
        Kind::Documents,
        Kind::Chats,
        Kind::Other,
    ];
}

const CHAT_FOLDERS: &[&str] = &["whatsapp", "whatsapp business", "telegram", "signal"];

const CHAT_PACKAGES: &[&str] = &[
    "com.whatsapp",
    "com.whatsapp.w4b",
    "org.telegram.messenger",
    "org.telegram.messenger.web",
    "org.telegram.messenger.beta",
    "org.thunderdog.challegram",
    "org.thoughtcrime.securesms",
    "com.viber.voip",
    "jp.naver.line.android",
    "com.tencent.mm",
    "com.facebook.orca",
    "com.facebook.mlite",
    "com.kakao.talk",
    "com.discord",
    "com.skype.raider",
    "im.vector.app",
];

const PHOTO_EXTS: &[&str] = &[
    "jpg", "jpeg", "jpe", "png", "gif", "webp", "heic", "heif", "avif", "bmp", "tif", "tiff",
    "ico", "svg", "jfif", "dng", "raw", "cr2", "cr3", "nef", "nrw", "arw", "srf", "sr2", "orf",
    "rw2", "raf", "pef", "srw", "3fr", "erf", "kdc", "dcr", "iiq", "gpr",
];

const VIDEO_EXTS: &[&str] = &[
    "mp4", "m4v", "mov", "mkv", "webm", "3gp", "3g2", "avi", "wmv", "flv", "f4v", "ts", "mts",
    "m2ts", "mpg", "mpeg", "vob", "ogv", "asf", "divx",
];

const MUSIC_EXTS: &[&str] = &[
    "mp3", "m4a", "aac", "flac", "wav", "ogg", "oga", "opus", "amr", "awb", "wma", "aiff", "aif",
    "alac", "ape", "mid", "midi", "ac3", "mka", "3ga", "m4b", "m4r",
];

const DOCUMENT_EXTS: &[&str] = &[
    "pdf", "txt", "md", "rtf", "csv", "tsv", "json", "xml", "html", "htm", "ics", "vcf", "epub",
    "mobi", "azw", "azw3", "djvu", "doc", "docx", "docm", "dotx", "xls", "xlsx", "xlsm", "xltx",
    "ppt", "pptx", "pptm", "potx", "odt", "ods", "odp", "odg", "pages", "numbers", "key", "zip",
    "7z", "rar", "tar", "gz", "tgz", "bz2", "xz",
];

/// Sorts a file using its path inside the backup, where the first part is the storage label.
pub fn kind_of(relative: &str) -> Kind {
    let mut parts = relative.split('/').filter(|p| !p.is_empty());
    // Skip the storage label (for example, "Internal storage").
    parts.next();
    let rest: Vec<&str> = parts.collect();
    let Some(&file_name) = rest.last() else {
        return Kind::Other;
    };
    if is_chat_path(&rest) {
        return Kind::Chats;
    }
    let Some(ext) = extension(file_name) else {
        return Kind::Other;
    };
    let lower = ext.to_ascii_lowercase();
    let ext = lower.as_str();
    if PHOTO_EXTS.contains(&ext) {
        Kind::Photos
    } else if VIDEO_EXTS.contains(&ext) {
        Kind::Videos
    } else if MUSIC_EXTS.contains(&ext) {
        Kind::Music
    } else if DOCUMENT_EXTS.contains(&ext) {
        Kind::Documents
    } else {
        Kind::Other
    }
}

fn is_chat_path(parts: &[&str]) -> bool {
    match parts {
        [first, _, ..] if CHAT_FOLDERS.iter().any(|f| first.eq_ignore_ascii_case(f)) => true,
        [android, sub, package, _, ..] => {
            android.eq_ignore_ascii_case("android")
                && (sub.eq_ignore_ascii_case("media") || sub.eq_ignore_ascii_case("data"))
                && CHAT_PACKAGES
                    .iter()
                    .any(|p| package.eq_ignore_ascii_case(p))
        }
        _ => false,
    }
}

fn extension(file_name: &str) -> Option<&str> {
    let (stem, ext) = file_name.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() {
        return None;
    }
    Some(ext)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_order_and_serde_names_match_contract() {
        assert_eq!(
            Kind::ALL,
            [
                Kind::Photos,
                Kind::Videos,
                Kind::Music,
                Kind::Documents,
                Kind::Chats,
                Kind::Other,
            ]
        );
        for window in Kind::ALL.windows(2) {
            assert!(window[0] < window[1]);
        }
        let encoded: Vec<String> = Kind::ALL
            .iter()
            .map(|k| serde_json::to_string(k).unwrap())
            .collect();
        assert_eq!(
            encoded,
            vec![
                "\"photos\"",
                "\"videos\"",
                "\"music\"",
                "\"documents\"",
                "\"chats\"",
                "\"other\"",
            ]
        );
    }

    #[test]
    fn sorts_paths_by_chat_folder_then_extension() {
        let cases = [
            // Chat folders take priority over any extension.
            (
                "Internal storage/WhatsApp/Media/WhatsApp Images/IMG-1.jpg",
                Kind::Chats,
            ),
            (
                "SD card 1234/WhatsApp Business/Databases/msgstore.db.crypt14",
                Kind::Chats,
            ),
            (
                "Internal storage/Telegram/Telegram Video/clip.mp4",
                Kind::Chats,
            ),
            ("Internal storage/signal/backups/backup.bin", Kind::Chats),
            (
                "Internal storage/Android/media/com.whatsapp/WhatsApp/Media/a.opus",
                Kind::Chats,
            ),
            (
                "Internal storage/Android/media/com.whatsapp.w4b/a.pdf",
                Kind::Chats,
            ),
            (
                "Internal storage/Android/data/org.telegram.messenger/files/a.mp4",
                Kind::Chats,
            ),
            (
                "Internal storage/Android/data/org.thoughtcrime.securesms/files/a.jpg",
                Kind::Chats,
            ),
            (
                "Internal storage/Android/MEDIA/COM.VIBER.VOIP/note.txt",
                Kind::Chats,
            ),
            // Names that merely contain a chat word, or sit deeper/at root, are not chats.
            ("Internal storage/WhatsApp", Kind::Other),
            ("Internal storage/WhatsApp.jpg", Kind::Photos),
            ("Internal storage/My WhatsApp/a.jpg", Kind::Photos),
            ("Internal storage/WhatsApp backup/a.mp4", Kind::Videos),
            ("Internal storage/DCIM/WhatsApp/a.jpg", Kind::Photos),
            ("Internal storage/Telegrams/a.txt", Kind::Documents),
            (
                "Internal storage/Android/media/com.whatsapp.fake/a.jpg",
                Kind::Photos,
            ),
            ("Internal storage/Android/media/com.whatsapp", Kind::Other),
            (
                "Internal storage/Android/obb/com.whatsapp/a.jpg",
                Kind::Photos,
            ),
            (
                "Internal storage/sub/Android/media/com.whatsapp/a.jpg",
                Kind::Photos,
            ),
            // Photos, including modern and raw formats, ignoring case.
            ("Internal storage/DCIM/IMG_001.JPG", Kind::Photos),
            ("Internal storage/DCIM/shot.HeIc", Kind::Photos),
            ("Internal storage/DCIM/shot.heif", Kind::Photos),
            ("Internal storage/DCIM/web.AVIF", Kind::Photos),
            ("Internal storage/Pictures/pic.webp", Kind::Photos),
            ("Internal storage/DCIM/raw.DNG", Kind::Photos),
            ("Internal storage/DCIM/raw.cr3", Kind::Photos),
            ("Internal storage/DCIM/raw.NEF", Kind::Photos),
            ("Internal storage/DCIM/raw.arw", Kind::Photos),
            ("Internal storage/DCIM/raw.orf", Kind::Photos),
            ("Internal storage/DCIM/raw.rw2", Kind::Photos),
            ("Internal storage/DCIM/raw.raf", Kind::Photos),
            // Videos.
            ("Internal storage/Movies/clip.mp4", Kind::Videos),
            ("Internal storage/Movies/old.3GP", Kind::Videos),
            ("Internal storage/Movies/film.mkv", Kind::Videos),
            ("Internal storage/Movies/web.WebM", Kind::Videos),
            ("Internal storage/Movies/phone.MOV", Kind::Videos),
            // Music and audio.
            ("Internal storage/Music/song.mp3", Kind::Music),
            ("Internal storage/Recordings/voice.opus", Kind::Music),
            ("Internal storage/Recordings/voice.M4A", Kind::Music),
            ("Internal storage/Music/album.flac", Kind::Music),
            ("Internal storage/Recordings/old.AMR", Kind::Music),
            // Documents.
            ("Internal storage/Download/report.PDF", Kind::Documents),
            ("Internal storage/Download/sheet.xlsx", Kind::Documents),
            ("Internal storage/Download/letter.Docx", Kind::Documents),
            ("Internal storage/Download/slides.pptx", Kind::Documents),
            ("Internal storage/Download/notes.txt", Kind::Documents),
            ("Internal storage/Download/data.CSV", Kind::Documents),
            ("Internal storage/Download/book.epub", Kind::Documents),
            ("Internal storage/Download/archive.ZIP", Kind::Documents),
            // Missing/unknown extensions and dot-files are Other.
            ("Internal storage/Download/noext", Kind::Other),
            ("Internal storage/Download/unknown.xyz", Kind::Other),
            ("Internal storage/Download/.jpg", Kind::Other),
            ("Internal storage/Download/.nomedia", Kind::Other),
            ("Internal storage/Download/trailing.", Kind::Other),
            ("Internal storage/", Kind::Other),
            ("", Kind::Other),
            // Awkward names and non-Latin text.
            ("Internal storage/படம்/விடுமுறை 😀.heic", Kind::Photos),
            ("Internal storage/음악/노래.flac", Kind::Music),
            ("Internal storage/line1\nline2/it's a.pdf", Kind::Documents),
            ("Internal storage/WhatsApp/படம்\n😀.bin", Kind::Chats),
            ("Internal storage/a/back\\slash.jpg", Kind::Photos),
            ("Internal storage/a/.hidden.jpg", Kind::Photos),
            ("Internal storage/a/bad%FFname.MP4", Kind::Videos),
        ];

        for (path, expected) in cases {
            assert_eq!(kind_of(path), expected, "path was: {path}");
        }
    }
}
