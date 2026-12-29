use crate::personal::contacts::{Contact, Detail};
use anyhow::Result;
use std::collections::{hash_map::Entry as MapEntry, HashMap};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, ErrorKind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) const CONTACTS_UNREADABLE_NOTE: &str =
    "Your saved contacts could not be read, so chats show phone numbers.";
const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

pub(crate) struct LoadedNames {
    pub(crate) names: ContactNames,
    pub(crate) note: Option<&'static str>,
}

impl LoadedNames {
    fn empty() -> Self {
        Self {
            names: ContactNames::empty(),
            note: None,
        }
    }

    fn unreadable() -> Self {
        Self {
            names: ContactNames::empty(),
            note: Some(CONTACTS_UNREADABLE_NOTE),
        }
    }
}

pub(crate) struct ContactNames {
    by_number: HashMap<String, String>,
}

// Keep names and phone numbers out of debug output.
impl fmt::Debug for ContactNames {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContactNames")
            .field("count", &self.by_number.len())
            .finish()
    }
}

impl ContactNames {
    pub(crate) fn empty() -> Self {
        Self {
            by_number: HashMap::new(),
        }
    }

    pub(crate) fn format_jid(
        &self,
        user: Option<&str>,
        server: Option<&str>,
        raw: Option<&str>,
    ) -> Option<String> {
        if self.by_number.is_empty() {
            return None;
        }
        let (user, server) = match (user, server) {
            (Some(user), Some(server)) => (user, server),
            (None, None) => {
                let raw = raw?;
                let (user, server) = raw.split_once('@')?;
                if server.contains('@') {
                    return None;
                }
                (user, server)
            }
            _ => return None,
        };
        if server != "s.whatsapp.net"
            || user.is_empty()
            || !user.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let name = self.by_number.get(user)?;
        Some(format!("{name} (+{user})"))
    }
}

enum Holder {
    One { id: i64, name: Option<String> },
    Ambiguous,
}

struct Stopped;

enum ReadFault {
    Stopped,
    Unreadable,
}

pub(crate) fn load(folder: &Path, stop: &AtomicBool) -> Result<LoadedNames> {
    if stop.load(Ordering::SeqCst) {
        return Err(crate::adb::Error::Stopped.into());
    }
    let personal = folder.join("Personal");
    match fs::symlink_metadata(&personal) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            return Ok(LoadedNames::unreadable());
        }
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(LoadedNames::empty()),
        Err(_) => return Ok(LoadedNames::unreadable()),
    }
    let path = personal.join("contacts.jsonl");
    let link_meta = match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
            return Ok(LoadedNames::unreadable());
        }
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(LoadedNames::empty()),
        Err(_) => return Ok(LoadedNames::unreadable()),
    };
    if link_meta.len() > MAX_FILE_BYTES {
        return Ok(LoadedNames::unreadable());
    }
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(_) => return Ok(LoadedNames::unreadable()),
    };
    let open_meta = match file.metadata() {
        Ok(meta) => meta,
        Err(_) => return Ok(LoadedNames::unreadable()),
    };
    if !open_meta.is_file()
        || open_meta.len() > MAX_FILE_BYTES
        || !same_file(&link_meta, &open_meta)
    {
        return Ok(LoadedNames::unreadable());
    }
    let mut reader = BufReader::new(file);
    match load_from_reader(&mut reader, stop) {
        Ok(loaded) => Ok(loaded),
        Err(Stopped) => Err(crate::adb::Error::Stopped.into()),
    }
}

#[cfg(unix)]
fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_file(_a: &fs::Metadata, _b: &fs::Metadata) -> bool {
    true
}

fn load_from_reader(
    reader: &mut impl BufRead,
    stop: &AtomicBool,
) -> std::result::Result<LoadedNames, Stopped> {
    let mut entries: HashMap<String, Holder> = HashMap::new();
    let mut line = Vec::new();
    let mut total_bytes = 0u64;
    loop {
        if stop.load(Ordering::SeqCst) {
            return Err(Stopped);
        }
        match read_bounded_line(reader, &mut line, &mut total_bytes, stop) {
            Ok(true) => {}
            Ok(false) => break,
            Err(ReadFault::Stopped) => return Err(Stopped),
            Err(ReadFault::Unreadable) => return Ok(LoadedNames::unreadable()),
        }
        if stop.load(Ordering::SeqCst) {
            return Err(Stopped);
        }
        let trimmed = trim_ascii_whitespace(&line);
        if trimmed.is_empty() {
            continue;
        }
        let Ok(contact) = serde_json::from_slice::<Contact>(trimmed) else {
            return Ok(LoadedNames::unreadable());
        };
        let name = contact
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        for detail in &contact.details {
            let Detail::Phone { number, .. } = detail else {
                continue;
            };
            let Some(digits) = normalize_phone(number) else {
                continue;
            };
            match entries.entry(digits) {
                MapEntry::Vacant(slot) => {
                    slot.insert(Holder::One {
                        id: contact.id,
                        name: name.clone(),
                    });
                }
                MapEntry::Occupied(mut slot) => match slot.get() {
                    Holder::One { id, .. } if *id != contact.id => {
                        slot.insert(Holder::Ambiguous);
                    }
                    Holder::One { .. } | Holder::Ambiguous => {}
                },
            }
        }
    }
    if stop.load(Ordering::SeqCst) {
        return Err(Stopped);
    }
    let by_number = entries
        .into_iter()
        .filter_map(|(number, holder)| match holder {
            Holder::One {
                name: Some(name), ..
            } => Some((number, name)),
            Holder::One { name: None, .. } | Holder::Ambiguous => None,
        })
        .collect();
    Ok(LoadedNames {
        names: ContactNames { by_number },
        note: None,
    })
}

fn read_bounded_line(
    reader: &mut impl BufRead,
    buf: &mut Vec<u8>,
    total_bytes: &mut u64,
    stop: &AtomicBool,
) -> std::result::Result<bool, ReadFault> {
    buf.clear();
    loop {
        if stop.load(Ordering::SeqCst) {
            return Err(ReadFault::Stopped);
        }
        let available = match reader.fill_buf() {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(ReadFault::Unreadable),
        };
        if available.is_empty() {
            return Ok(!buf.is_empty());
        }
        let (take, found_newline) = match available.iter().position(|&b| b == b'\n') {
            Some(idx) => (idx.checked_add(1).ok_or(ReadFault::Unreadable)?, true),
            None => (available.len(), false),
        };
        let next_line_len = buf.len().checked_add(take).ok_or(ReadFault::Unreadable)?;
        if next_line_len > MAX_LINE_BYTES {
            return Err(ReadFault::Unreadable);
        }
        let next_total = total_bytes
            .checked_add(take as u64)
            .ok_or(ReadFault::Unreadable)?;
        if next_total > MAX_FILE_BYTES {
            return Err(ReadFault::Unreadable);
        }
        buf.extend_from_slice(&available[..take]);
        reader.consume(take);
        *total_bytes = next_total;
        if found_newline {
            return Ok(true);
        }
    }
}

fn trim_ascii_whitespace(mut bytes: &[u8]) -> &[u8] {
    while let Some((first, rest)) = bytes.split_first() {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    while let Some((last, rest)) = bytes.split_last() {
        if last.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

fn normalize_phone(raw: &str) -> Option<String> {
    let rest = raw
        .trim_start_matches([' ', '\u{00A0}'])
        .strip_prefix('+')?;
    let mut digits = String::with_capacity(15);
    for ch in rest.chars() {
        if matches!(ch, ' ' | '\u{00A0}' | '-' | '.' | '/' | '(' | ')') {
            continue;
        }
        if !ch.is_ascii_digit() || digits.len() == 15 {
            return None;
        }
        digits.push(ch);
    }
    (7..=15).contains(&digits.len()).then_some(digits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::personal::contacts::PhoneKind;
    use std::io::Cursor;
    use std::sync::Arc;
    use tempfile::tempdir;

    fn contact_line(id: i64, name: Option<&str>, numbers: &[&str]) -> String {
        let details = numbers
            .iter()
            .map(|number| Detail::Phone {
                number: (*number).to_string(),
                phone_kind: PhoneKind::Mobile,
                label: None,
                primary: false,
            })
            .collect();
        let contact = Contact {
            id,
            display_name: name.map(str::to_string),
            starred: false,
            photo: None,
            details,
        };
        serde_json::to_string(&contact).expect("contact json")
    }

    #[test]
    fn normalize_phone_accepts_only_strict_international_digits() {
        assert_eq!(
            normalize_phone("+910001112222").as_deref(),
            Some("910001112222")
        );
        assert_eq!(
            normalize_phone("  \u{00A0}+91\u{00A0}(000) 111-22.22/ ").as_deref(),
            Some("910001112222")
        );
        assert_eq!(normalize_phone("+1234567").as_deref(), Some("1234567"));
        assert_eq!(
            normalize_phone("+123456789012345").as_deref(),
            Some("123456789012345")
        );
        for rejected in [
            "",
            "+",
            "+123456",
            "+1234567890123456",
            "910001112222",
            "00910001112222",
            "+91 0001112222 ext 4",
            "+91 0001112222*1",
            "+91 0001112222#",
            "+91 0001112222;12",
            "++910001112222",
            "+91\t0001112222",
            "+٩١٠٠٠١١١٢٢٢٢",
        ] {
            assert_eq!(
                normalize_phone(rejected),
                None,
                "should reject {rejected:?}"
            );
        }
    }

    #[test]
    fn shared_blank_and_duplicate_numbers_follow_rules() {
        let content = [
            contact_line(1, Some("Same"), &["+91 000 111 2222"]),
            contact_line(2, Some("Same"), &["+91-000-111-2222"]),
            contact_line(3, Some("Twice"), &["+91 000 333 4444", "+91-000-333-4444"]),
            contact_line(4, Some("   "), &["+910005556666"]),
            contact_line(5, None, &["+910007778888"]),
            contact_line(6, Some("Named"), &["+910007778888"]),
        ]
        .join("\n");
        let loaded = load_from_reader(
            &mut Cursor::new(content.as_bytes()),
            &AtomicBool::new(false),
        )
        .ok()
        .expect("load succeeds");
        assert_eq!(loaded.note, None);
        assert_eq!(
            loaded
                .names
                .format_jid(Some("910001112222"), Some("s.whatsapp.net"), None),
            None
        );
        assert_eq!(
            loaded
                .names
                .format_jid(Some("910003334444"), Some("s.whatsapp.net"), None)
                .as_deref(),
            Some("Twice (+910003334444)")
        );
        assert_eq!(
            loaded
                .names
                .format_jid(Some("910005556666"), Some("s.whatsapp.net"), None),
            None
        );
        assert_eq!(
            loaded
                .names
                .format_jid(Some("910007778888"), Some("s.whatsapp.net"), None),
            None
        );
    }

    #[test]
    fn format_jid_checks_server_digits_and_raw_fallback_strictly() {
        let content = contact_line(1, Some("Private Person"), &["+910001112222"]);
        let loaded = load_from_reader(
            &mut Cursor::new(content.as_bytes()),
            &AtomicBool::new(false),
        )
        .ok()
        .expect("load succeeds");
        let names = loaded.names;
        assert_eq!(
            names
                .format_jid(
                    Some("910001112222"),
                    Some("s.whatsapp.net"),
                    Some("ignored@g.us"),
                )
                .as_deref(),
            Some("Private Person (+910001112222)")
        );
        assert_eq!(
            names
                .format_jid(None, None, Some("910001112222@s.whatsapp.net"))
                .as_deref(),
            Some("Private Person (+910001112222)")
        );
        for (u, s, r) in [
            (
                Some("910001112222"),
                Some("g.us"),
                Some("910001112222@s.whatsapp.net"),
            ),
            (Some("910001112222"), Some("lid"), None),
            (Some("910001112222"), Some("broadcast"), None),
            (Some("status"), Some("broadcast"), None),
            (Some("910001112222"), Some("S.WHATSAPP.NET"), None),
            (Some("910001112222:1"), Some("s.whatsapp.net"), None),
            (Some("+910001112222"), Some("s.whatsapp.net"), None),
            (Some("440001112222"), Some("s.whatsapp.net"), None),
            (Some("0001112222"), Some("s.whatsapp.net"), None),
            (
                Some("910001112222"),
                None,
                Some("910001112222@s.whatsapp.net"),
            ),
            (None, None, Some("910001112222@s.whatsapp.net@evil")),
        ] {
            assert_eq!(names.format_jid(u, s, r), None, "{u:?} {s:?} {r:?}");
        }
        let debug = format!("{names:?}");
        assert!(!debug.contains("Private Person"));
        assert!(!debug.contains("910001112222"));
    }

    #[test]
    fn broken_line_or_oversized_line_discards_all_names_and_returns_note() {
        let mixed = format!(
            "{}\nnot-a-contact\n",
            contact_line(1, Some("Hidden"), &["+910001112222"])
        );
        let loaded = load_from_reader(&mut Cursor::new(mixed.as_bytes()), &AtomicBool::new(false))
            .ok()
            .expect("returns note instead of failing");
        assert_eq!(loaded.note, Some(CONTACTS_UNREADABLE_NOTE));
        assert_eq!(
            loaded
                .names
                .format_jid(Some("910001112222"), Some("s.whatsapp.net"), None),
            None
        );

        let oversized = vec![b'a'; MAX_LINE_BYTES + 1];
        let loaded = load_from_reader(&mut Cursor::new(oversized), &AtomicBool::new(false))
            .ok()
            .expect("oversized line returns note");
        assert_eq!(loaded.note, Some(CONTACTS_UNREADABLE_NOTE));
    }

    #[test]
    fn stop_flag_stops_reading_between_lines() {
        struct StoppingReader {
            first: String,
            step: usize,
            stop: Arc<AtomicBool>,
        }
        impl io::Read for StoppingReader {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Ok(0)
            }
        }
        impl BufRead for StoppingReader {
            fn fill_buf(&mut self) -> io::Result<&[u8]> {
                match self.step {
                    0 => Ok(self.first.as_bytes()),
                    _ => panic!("must not read past stopped line"),
                }
            }
            fn consume(&mut self, _amt: usize) {
                if self.step == 0 {
                    self.stop.store(true, Ordering::SeqCst);
                }
                self.step += 1;
            }
        }

        let stop = Arc::new(AtomicBool::new(false));
        let mut reader = StoppingReader {
            first: format!("{}\n", contact_line(1, Some("One"), &["+910001112222"])),
            step: 0,
            stop: stop.clone(),
        };
        assert!(load_from_reader(&mut reader, &stop).is_err());
        assert_eq!(reader.step, 1);
    }

    #[test]
    fn load_handles_missing_file_directory_and_leaves_valid_file_unchanged() {
        let missing = tempdir().expect("tempdir");
        let loaded = load(missing.path(), &AtomicBool::new(false)).expect("missing ok");
        assert_eq!(loaded.note, None);

        let dir_case = tempdir().expect("tempdir");
        fs::create_dir_all(dir_case.path().join("Personal/contacts.jsonl")).expect("mkdir");
        let loaded = load(dir_case.path(), &AtomicBool::new(false)).expect("dir gives note");
        assert_eq!(loaded.note, Some(CONTACTS_UNREADABLE_NOTE));

        let valid = tempdir().expect("tempdir");
        let personal = valid.path().join("Personal");
        fs::create_dir(&personal).expect("personal dir");
        let path = personal.join("contacts.jsonl");
        let raw = format!("{}\n", contact_line(1, Some("One"), &["+910001112222"]));
        fs::write(&path, raw.as_bytes()).expect("write contacts");
        let loaded = load(valid.path(), &AtomicBool::new(false)).expect("valid ok");
        assert_eq!(loaded.note, None);
        assert_eq!(fs::read(&path).expect("read back"), raw.as_bytes());
    }
}
