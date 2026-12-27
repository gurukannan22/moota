//! Writes messages, contacts, calls, and calendar into `<backup>/Personal/`.

use crate::adb::{Error, Server};
use crate::content;
use crate::folder::{put_in_place, Parts};
use crate::personal::{calendar, calls, contacts, ical, messages, vcard};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const PERSONAL_DIR: &str = "Personal";
const ATTACHMENTS_DIR: &str = "attachments";
const ATTACHMENTS_INDEX: &str = "attachments.jsonl";
const MESSAGES_FILE: &str = "messages.jsonl";
const CONTACTS_JSONL_FILE: &str = "contacts.jsonl";
const CONTACTS_VCF_FILE: &str = "contacts.vcf";
const CALLS_FILE: &str = "calls.jsonl";
const CALENDAR_JSON_FILE: &str = "calendar.json";
const CALENDAR_ICS_FILE: &str = "calendar.ics";
const MMS_PART_URI: &str = "content://mms/part";
const COMPARE_CHUNK: usize = 64 * 1024;

const ALLOWED_EXTS: &[&str] = &[
    "jpg", "png", "gif", "webp", "heic", "heif", "bmp", "mp4", "3gp", "webm", "mp3", "m4a", "aac",
    "amr", "ogg", "wav", "vcf", "ics", "pdf", "txt", "bin",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PersonalKind {
    Messages,
    Contacts,
    Calls,
    Calendar,
}

impl PersonalKind {
    pub const ALL: [PersonalKind; 4] = [
        PersonalKind::Messages,
        PersonalKind::Contacts,
        PersonalKind::Calls,
        PersonalKind::Calendar,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonalProgress {
    pub kind: PersonalKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonalResult {
    pub kind: PersonalKind,
    pub saved: Option<usize>,
    pub attachments: usize,
    pub refused: Option<String>,
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct AttachmentKey {
    message: i64,
    date: i64,
    part: i64,
    content_type: String,
    name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AttachmentRecord {
    message: i64,
    date: i64,
    part: i64,
    content_type: String,
    name: Option<String>,
    file: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CalendarFile<'a> {
    calendars: &'a [calendar::Calendar],
    events: &'a [calendar::Event],
}

/// Saves the chosen personal kinds into `<folder>/Personal/`.
///
/// The caller must already hold the folder lock and `folder` must exist. Each kind is
/// attempted once in `PersonalKind::ALL` order, and its result is pushed before moving
/// on so earlier results remain if a later kind stops or loses the phone.
pub(crate) fn save_personal(
    server: &Server,
    serial: &str,
    folder: &Path,
    stamp: &str,
    kinds: &[PersonalKind],
    results: &mut Vec<PersonalResult>,
    progress: &mut dyn FnMut(&PersonalProgress),
) -> Result<()> {
    let mut parts = Parts::open(folder)?;
    for kind in PersonalKind::ALL {
        if !kinds.contains(&kind) {
            continue;
        }
        server.check_stopped()?;
        let outcome = match kind {
            PersonalKind::Messages => {
                save_messages(server, serial, folder, stamp, &mut parts, progress)?
            }
            PersonalKind::Contacts => {
                save_contacts(server, serial, folder, stamp, &mut parts, progress)?
            }
            PersonalKind::Calls => save_calls(server, serial, folder, stamp, &mut parts, progress)?,
            PersonalKind::Calendar => {
                save_calendar(server, serial, folder, stamp, &mut parts, progress)?
            }
        };
        results.push(outcome);
    }
    parts.clean();
    Ok(())
}

fn save_messages(
    server: &Server,
    serial: &str,
    folder: &Path,
    stamp: &str,
    parts: &mut Parts,
    progress: &mut dyn FnMut(&PersonalProgress),
) -> Result<PersonalResult> {
    progress(&PersonalProgress {
        kind: PersonalKind::Messages,
        done: None,
        total: None,
    });
    let mut data = match messages::read_messages(server, serial, &mut |_, _| {}) {
        Ok(data) => data,
        Err(Error::Refused(reason)) => return Ok(refused_result(PersonalKind::Messages, reason)),
        Err(err) => return Err(err.into()),
    };

    let total_attachments = data
        .items
        .iter()
        .map(|m| m.attachments.len() as u64)
        .sum::<u64>();
    let mut done_attachments = 0u64;
    let mut saved_attachments = 0usize;
    let mut refused_attachments = 0usize;

    let personal_dir = folder.join(PERSONAL_DIR);
    let index_path = personal_dir.join(ATTACHMENTS_INDEX);
    let index = read_attachment_index(&index_path)?;
    let mut index_file: Option<File> = None;

    for msg in &mut data.items {
        for att in &mut msg.attachments {
            server.check_stopped()?;
            let key = AttachmentKey {
                message: msg.id,
                date: msg.date,
                part: att.part,
                content_type: att.content_type.clone(),
                name: att.name.clone(),
            };

            if let Some(rel) = find_valid_indexed_file(&personal_dir, &index, &key) {
                att.file = Some(rel);
                saved_attachments += 1;
                done_attachments += 1;
                progress(&PersonalProgress {
                    kind: PersonalKind::Messages,
                    done: Some(done_attachments),
                    total: Some(total_attachments),
                });
                continue;
            }

            let uri = format!("{MMS_PART_URI}/{}", att.part);
            match content::read_item(server, serial, &uri) {
                Ok(bytes) => {
                    let digest = sha256_hex(&bytes);
                    let ext = ext_for_content_type(&att.content_type);
                    let rel = format!("{ATTACHMENTS_DIR}/{digest}.{ext}");
                    let target = personal_dir
                        .join(ATTACHMENTS_DIR)
                        .join(format!("{digest}.{ext}"));
                    let already_good = fs::symlink_metadata(&target)
                        .is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64)
                        && sha256_file(&target).is_ok_and(|sum| sum == digest);
                    if !already_good {
                        let (part_path, file) = parts.create()?;
                        let mut writer = BufWriter::new(file);
                        writer.write_all(&bytes)?;
                        finish(writer)?;
                        let older_local = format!("{PERSONAL_DIR}/{rel}");
                        put_in_place(folder, stamp, &older_local, &part_path, &target)?;
                        parts.placed(&part_path);
                    }
                    let record = AttachmentRecord {
                        message: msg.id,
                        date: msg.date,
                        part: att.part,
                        content_type: att.content_type.clone(),
                        name: att.name.clone(),
                        file: rel.clone(),
                    };
                    append_attachment_record(&mut index_file, &personal_dir, &index_path, &record)?;
                    att.file = Some(rel);
                    saved_attachments += 1;
                }
                Err(Error::Refused(_)) => {
                    att.file = None;
                    refused_attachments += 1;
                }
                Err(err) => return Err(err.into()),
            }

            done_attachments += 1;
            progress(&PersonalProgress {
                kind: PersonalKind::Messages,
                done: Some(done_attachments),
                total: Some(total_attachments),
            });
        }
    }

    let target = personal_dir.join(MESSAGES_FILE);
    if !data.items.is_empty() || target_exists(&target) {
        save_jsonl(
            folder,
            stamp,
            &format!("{PERSONAL_DIR}/{MESSAGES_FILE}"),
            &target,
            &data.items,
            parts,
        )?;
    }

    let mut problems = data.problems;
    push_counted(
        &mut problems,
        refused_attachments,
        "1 message attachment could not be copied.",
        "message attachments could not be copied.",
    );

    Ok(PersonalResult {
        kind: PersonalKind::Messages,
        saved: Some(data.items.len()),
        attachments: saved_attachments,
        refused: None,
        problems,
    })
}

fn save_contacts(
    server: &Server,
    serial: &str,
    folder: &Path,
    stamp: &str,
    parts: &mut Parts,
    progress: &mut dyn FnMut(&PersonalProgress),
) -> Result<PersonalResult> {
    progress(&PersonalProgress {
        kind: PersonalKind::Contacts,
        done: None,
        total: None,
    });
    let data = match contacts::read_contacts(server, serial) {
        Ok(data) => data,
        Err(Error::Refused(reason)) => return Ok(refused_result(PersonalKind::Contacts, reason)),
        Err(err) => return Err(err.into()),
    };

    let total_photos = data.items.iter().filter(|c| c.photo.is_some()).count() as u64;
    let mut done_photos = 0u64;
    let mut refused_photos = 0usize;

    let personal_dir = folder.join(PERSONAL_DIR);
    let jsonl_target = personal_dir.join(CONTACTS_JSONL_FILE);
    let vcf_target = personal_dir.join(CONTACTS_VCF_FILE);
    let write_vcf = !data.items.is_empty() || target_exists(&vcf_target);

    if write_vcf {
        let (part_path, file) = parts.create()?;
        let mut writer = BufWriter::new(file);
        for contact in &data.items {
            server.check_stopped()?;
            let photo_bytes = match &contact.photo {
                Some(photo) => {
                    let fetched = match contacts::read_photo(server, serial, photo) {
                        Ok(bytes) => Some(bytes),
                        Err(Error::Refused(_)) => {
                            refused_photos += 1;
                            None
                        }
                        Err(err) => return Err(err.into()),
                    };
                    done_photos += 1;
                    progress(&PersonalProgress {
                        kind: PersonalKind::Contacts,
                        done: Some(done_photos),
                        total: Some(total_photos),
                    });
                    fetched
                }
                None => None,
            };
            vcard::write_contact(&mut writer, contact, photo_bytes.as_deref())?;
        }
        finish(writer)?;
        place_if_changed(
            folder,
            stamp,
            &format!("{PERSONAL_DIR}/{CONTACTS_VCF_FILE}"),
            &part_path,
            &vcf_target,
            parts,
            false,
        )?;
    }

    if !data.items.is_empty() || target_exists(&jsonl_target) {
        save_jsonl(
            folder,
            stamp,
            &format!("{PERSONAL_DIR}/{CONTACTS_JSONL_FILE}"),
            &jsonl_target,
            &data.items,
            parts,
        )?;
    }

    let mut problems = data.problems;
    push_counted(
        &mut problems,
        refused_photos,
        "1 contact photo could not be copied.",
        "contact photos could not be copied.",
    );

    Ok(PersonalResult {
        kind: PersonalKind::Contacts,
        saved: Some(data.items.len()),
        attachments: 0,
        refused: None,
        problems,
    })
}

fn save_calls(
    server: &Server,
    serial: &str,
    folder: &Path,
    stamp: &str,
    parts: &mut Parts,
    progress: &mut dyn FnMut(&PersonalProgress),
) -> Result<PersonalResult> {
    progress(&PersonalProgress {
        kind: PersonalKind::Calls,
        done: None,
        total: None,
    });
    let data = match calls::read_calls(server, serial) {
        Ok(data) => data,
        Err(Error::Refused(reason)) => return Ok(refused_result(PersonalKind::Calls, reason)),
        Err(err) => return Err(err.into()),
    };

    let target = folder.join(PERSONAL_DIR).join(CALLS_FILE);
    if !data.items.is_empty() || target_exists(&target) {
        save_jsonl(
            folder,
            stamp,
            &format!("{PERSONAL_DIR}/{CALLS_FILE}"),
            &target,
            &data.items,
            parts,
        )?;
    }

    Ok(PersonalResult {
        kind: PersonalKind::Calls,
        saved: Some(data.items.len()),
        attachments: 0,
        refused: None,
        problems: data.problems,
    })
}

fn save_calendar(
    server: &Server,
    serial: &str,
    folder: &Path,
    stamp: &str,
    parts: &mut Parts,
    progress: &mut dyn FnMut(&PersonalProgress),
) -> Result<PersonalResult> {
    progress(&PersonalProgress {
        kind: PersonalKind::Calendar,
        done: None,
        total: None,
    });
    let data = match calendar::read_calendars(server, serial) {
        Ok(data) => data,
        Err(Error::Refused(reason)) => return Ok(refused_result(PersonalKind::Calendar, reason)),
        Err(err) => return Err(err.into()),
    };

    let personal_dir = folder.join(PERSONAL_DIR);
    let json_target = personal_dir.join(CALENDAR_JSON_FILE);
    let ics_target = personal_dir.join(CALENDAR_ICS_FILE);
    let has_any = !data.calendars.is_empty() || !data.events.is_empty();
    let mut write_problems = Vec::new();

    if has_any || target_exists(&ics_target) {
        let dtstamp_ms = now_millis()?;
        let (part_path, file) = parts.create()?;
        let mut writer = BufWriter::new(file);
        write_problems = ical::write_calendar(&mut writer, &data, dtstamp_ms)?;
        finish(writer)?;
        place_if_changed(
            folder,
            stamp,
            &format!("{PERSONAL_DIR}/{CALENDAR_ICS_FILE}"),
            &part_path,
            &ics_target,
            parts,
            true,
        )?;
    }

    if has_any || target_exists(&json_target) {
        let (part_path, file) = parts.create()?;
        let mut writer = BufWriter::new(file);
        let payload = CalendarFile {
            calendars: &data.calendars,
            events: &data.events,
        };
        serde_json::to_writer(&mut writer, &payload)?;
        finish(writer)?;
        place_if_changed(
            folder,
            stamp,
            &format!("{PERSONAL_DIR}/{CALENDAR_JSON_FILE}"),
            &part_path,
            &json_target,
            parts,
            false,
        )?;
    }

    let mut problems = data.problems;
    problems.append(&mut write_problems);

    Ok(PersonalResult {
        kind: PersonalKind::Calendar,
        saved: Some(data.events.len()),
        attachments: 0,
        refused: None,
        problems,
    })
}

fn save_jsonl<T: Serialize>(
    folder: &Path,
    stamp: &str,
    older_local: &str,
    target: &Path,
    items: &[T],
    parts: &mut Parts,
) -> Result<()> {
    let (part_path, file) = parts.create()?;
    let mut writer = BufWriter::new(file);
    for item in items {
        serde_json::to_writer(&mut writer, item)?;
        writer.write_all(b"\n")?;
    }
    finish(writer)?;
    place_if_changed(folder, stamp, older_local, &part_path, target, parts, false)
}

fn finish(mut writer: BufWriter<File>) -> io::Result<()> {
    writer.flush()?;
    let file = writer.into_inner().map_err(|e| e.into_error())?;
    file.sync_all()?;
    drop(file);
    Ok(())
}

fn place_if_changed(
    folder: &Path,
    stamp: &str,
    older_local: &str,
    part: &Path,
    target: &Path,
    parts: &mut Parts,
    ignore_dtstamp: bool,
) -> Result<()> {
    let equal = if ignore_dtstamp {
        ics_files_equal(part, target)?
    } else {
        files_equal(part, target)?
    };
    if equal {
        parts.delete(part)?;
        return Ok(());
    }
    put_in_place(folder, stamp, older_local, part, target)?;
    parts.placed(part);
    Ok(())
}

fn files_equal(part: &Path, target: &Path) -> io::Result<bool> {
    let target_meta = match fs::symlink_metadata(target) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if !target_meta.is_file() {
        return Ok(false);
    }
    let part_meta = fs::metadata(part)?;
    if part_meta.len() != target_meta.len() {
        return Ok(false);
    }
    let mut a = File::open(part)?;
    let mut b = File::open(target)?;
    let mut buf_a = vec![0u8; COMPARE_CHUNK];
    let mut buf_b = vec![0u8; COMPARE_CHUNK];
    loop {
        let n_a = read_full_or_eof(&mut a, &mut buf_a)?;
        let n_b = read_full_or_eof(&mut b, &mut buf_b)?;
        if n_a != n_b || buf_a[..n_a] != buf_b[..n_b] {
            return Ok(false);
        }
        if n_a == 0 {
            return Ok(true);
        }
    }
}

fn read_full_or_eof(reader: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

fn ics_files_equal(part: &Path, target: &Path) -> io::Result<bool> {
    let target_meta = match fs::symlink_metadata(target) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if !target_meta.is_file() {
        return Ok(false);
    }
    let mut a = BufReader::new(File::open(part)?);
    let mut b = BufReader::new(File::open(target)?);
    let mut line_a = Vec::new();
    let mut line_b = Vec::new();
    loop {
        let n_a = next_non_dtstamp_line(&mut a, &mut line_a)?;
        let n_b = next_non_dtstamp_line(&mut b, &mut line_b)?;
        if n_a != n_b || line_a != line_b {
            return Ok(false);
        }
        if n_a == 0 {
            return Ok(true);
        }
    }
}

fn next_non_dtstamp_line(reader: &mut impl BufRead, buf: &mut Vec<u8>) -> io::Result<usize> {
    loop {
        buf.clear();
        let n = reader.read_until(b'\n', buf)?;
        if n == 0 || !buf.starts_with(b"DTSTAMP:") {
            return Ok(n);
        }
    }
}

fn target_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn refused_result(kind: PersonalKind, reason: String) -> PersonalResult {
    PersonalResult {
        kind,
        saved: None,
        attachments: 0,
        refused: Some(reason),
        problems: Vec::new(),
    }
}

fn push_counted(problems: &mut Vec<String>, count: usize, one: &str, many_suffix: &str) {
    if count == 1 {
        problems.push(one.to_string());
    } else if count > 1 {
        problems.push(format!("{count} {many_suffix}"));
    }
}

fn ext_for_content_type(raw: &str) -> &'static str {
    let base = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/heic" => "heic",
        "image/heif" => "heif",
        "image/bmp" => "bmp",
        "video/mp4" => "mp4",
        "video/3gpp" | "audio/3gpp" => "3gp",
        "video/webm" => "webm",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/mp4" => "m4a",
        "audio/aac" => "aac",
        "audio/amr" => "amr",
        "audio/ogg" => "ogg",
        "audio/wav" | "audio/x-wav" => "wav",
        "text/vcard" | "text/x-vcard" => "vcf",
        "text/calendar" => "ics",
        "application/pdf" => "pdf",
        "text/plain" => "txt",
        _ => "bin",
    }
}

fn is_safe_attachment_rel(rel: &str) -> Option<&str> {
    let name = rel.strip_prefix("attachments/")?;
    let (hex, ext) = name.split_once('.')?;
    let hex_ok = hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if hex_ok && ALLOWED_EXTS.contains(&ext) {
        Some(hex)
    } else {
        None
    }
}

fn find_valid_indexed_file(
    personal_dir: &Path,
    index: &HashMap<AttachmentKey, String>,
    key: &AttachmentKey,
) -> Option<String> {
    let rel = index.get(key)?;
    let expected_hex = is_safe_attachment_rel(rel)?;
    let path = attachment_path(personal_dir, rel);
    if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
        return None;
    }
    let actual = sha256_file(&path).ok()?;
    (actual == expected_hex).then(|| rel.clone())
}

fn attachment_path(personal_dir: &Path, rel: &str) -> PathBuf {
    let mut path = personal_dir.to_path_buf();
    path.extend(rel.split('/'));
    path
}

fn read_attachment_index(path: &Path) -> Result<HashMap<AttachmentKey, String>> {
    let mut map = HashMap::new();
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(map),
        Err(e) => return Err(e).context("could not read the attachments index"),
    };
    for line in BufReader::new(file).split(b'\n') {
        let bytes = line.context("could not read the attachments index")?;
        // Skip damaged lines and reject any path that does not match our safe format.
        let Ok(record) = serde_json::from_slice::<AttachmentRecord>(&bytes) else {
            continue;
        };
        if is_safe_attachment_rel(&record.file).is_none() {
            continue;
        }
        let key = AttachmentKey {
            message: record.message,
            date: record.date,
            part: record.part,
            content_type: record.content_type,
            name: record.name,
        };
        map.insert(key, record.file);
    }
    Ok(map)
}

fn append_attachment_record(
    slot: &mut Option<File>,
    personal_dir: &Path,
    index_path: &Path,
    record: &AttachmentRecord,
) -> Result<()> {
    let file = match slot {
        Some(file) => file,
        None => {
            fs::create_dir_all(personal_dir)
                .with_context(|| format!("could not create {}", personal_dir.display()))?;
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(index_path)
                .with_context(|| format!("could not open {}", index_path.display()))?;
            // Ends a line that a crash may have cut short, so the next entry starts clean.
            file.write_all(b"\n")?;
            slot.insert(file)
        }
    };
    let mut line = serde_json::to_vec(record)?;
    line.push(b'\n');
    file.write_all(&line)?;
    file.sync_data()?;
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; COMPARE_CHUNK];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn now_millis() -> Result<i64> {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("the computer's clock is set before 1970")?
        .as_millis();
    i64::try_from(ms).context("the computer's clock is out of range")
}

#[cfg(test)]
mod tests {
    use super::*;
    use fake_phone::{FakePhone, Value};
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use std::time::Duration;

    const SMS_URI: &str = "content://sms";
    const MMS_URI: &str = "content://mms";
    const MMS_PART_URI: &str = "content://mms/part";
    const CONVERSATIONS_URI: &str = "content://mms-sms/conversations?simple=true";
    const CANONICAL_URI: &str = "content://mms-sms/canonical-addresses";
    const CONTACTS_URI: &str = "content://com.android.contacts/contacts";
    const DATA_URI: &str = "content://com.android.contacts/data";
    const GROUPS_URI: &str = "content://com.android.contacts/groups";
    const CALLS_URI: &str = "content://call_log/calls";
    const CALENDARS_URI: &str = "content://com.android.calendar/calendars";
    const EVENTS_URI: &str = "content://com.android.calendar/events";
    const REMINDERS_URI: &str = "content://com.android.calendar/reminders";
    const ATTENDEES_URI: &str = "content://com.android.calendar/attendees";
    const SAMPLE_TIME_MS: i64 = 1_767_225_600_000;

    fn empty_table(phone: &FakePhone, uri: &str, cols: &[(&str, Value)]) {
        phone.put_row(uri, cols);
        phone.remove_row(uri, 1);
    }

    fn seed_empty_all(phone: &FakePhone) {
        empty_table(
            phone,
            SMS_URI,
            &[
                ("_id", Value::Int(1)),
                ("date", Value::Int(0)),
                ("type", Value::Int(1)),
                ("thread_id", Value::Int(1)),
                ("read", Value::Int(1)),
                ("address", Value::Null),
                ("body", Value::Null),
            ],
        );
        empty_table(
            phone,
            MMS_URI,
            &[
                ("_id", Value::Int(1)),
                ("date", Value::Int(0)),
                ("msg_box", Value::Int(1)),
                ("thread_id", Value::Int(1)),
                ("read", Value::Int(1)),
                ("m_type", Value::Int(132)),
                ("sub_cs", Value::Null),
                ("sub", Value::Null),
            ],
        );
        empty_table(
            phone,
            MMS_PART_URI,
            &[
                ("_id", Value::Int(1)),
                ("mid", Value::Int(1)),
                ("seq", Value::Int(0)),
                ("chset", Value::Null),
                ("ct", Value::Null),
                ("name", Value::Null),
                ("cl", Value::Null),
                ("text", Value::Null),
            ],
        );
        empty_table(
            phone,
            CONVERSATIONS_URI,
            &[("_id", Value::Int(1)), ("recipient_ids", Value::Null)],
        );
        empty_table(
            phone,
            CANONICAL_URI,
            &[("_id", Value::Int(1)), ("address", Value::Null)],
        );
        empty_table(
            phone,
            CONTACTS_URI,
            &[
                ("_id", Value::Int(1)),
                ("starred", Value::Int(0)),
                ("photo_id", Value::Null),
                ("photo_file_id", Value::Null),
                ("display_name", Value::Null),
            ],
        );
        let mut data_cols = vec![
            ("_id", Value::Int(1)),
            ("contact_id", Value::Int(1)),
            ("raw_contact_id", Value::Int(1)),
            ("name_raw_contact_id", Value::Int(1)),
            ("is_primary", Value::Int(0)),
            ("is_super_primary", Value::Int(0)),
            ("mimetype", Value::Null),
        ];
        for name in [
            "data1", "data2", "data3", "data4", "data5", "data6", "data7", "data8", "data9",
            "data10",
        ] {
            data_cols.push((name, Value::Null));
        }
        empty_table(phone, DATA_URI, &data_cols);
        empty_table(
            phone,
            GROUPS_URI,
            &[
                ("_id", Value::Int(1)),
                ("deleted", Value::Int(0)),
                ("title", Value::Null),
            ],
        );
        empty_table(
            phone,
            CALLS_URI,
            &[
                ("_id", Value::Int(1)),
                ("date", Value::Int(0)),
                ("duration", Value::Int(0)),
                ("type", Value::Int(1)),
                ("presentation", Value::Int(1)),
                ("features", Value::Int(0)),
                ("is_read", Value::Int(1)),
                ("number", Value::Null),
                ("post_dial_digits", Value::Null),
                ("via_number", Value::Null),
                ("name", Value::Null),
                ("numberlabel", Value::Null),
                ("countryiso", Value::Null),
                ("geocoded_location", Value::Null),
                ("subscription_id", Value::Null),
            ],
        );
        empty_table(
            phone,
            CALENDARS_URI,
            &[
                ("_id", Value::Int(1)),
                ("deleted", Value::Int(0)),
                ("calendar_displayName", Value::Null),
                ("account_name", Value::Null),
                ("account_type", Value::Null),
                ("calendar_timezone", Value::Null),
            ],
        );
        empty_table(
            phone,
            EVENTS_URI,
            &[
                ("_id", Value::Int(1)),
                ("calendar_id", Value::Int(1)),
                ("dtstart", Value::Int(0)),
                ("dtend", Value::Int(0)),
                ("allDay", Value::Int(0)),
                ("eventStatus", Value::Int(1)),
                ("availability", Value::Int(0)),
                ("accessLevel", Value::Int(0)),
                ("original_id", Value::Null),
                ("originalInstanceTime", Value::Null),
                ("originalAllDay", Value::Null),
                ("deleted", Value::Int(0)),
                ("title", Value::Null),
                ("description", Value::Null),
                ("eventLocation", Value::Null),
                ("eventTimezone", Value::Null),
                ("eventEndTimezone", Value::Null),
                ("duration", Value::Null),
                ("rrule", Value::Null),
                ("rdate", Value::Null),
                ("exrule", Value::Null),
                ("exdate", Value::Null),
                ("organizer", Value::Null),
                ("uid2445", Value::Null),
            ],
        );
        empty_table(
            phone,
            REMINDERS_URI,
            &[
                ("_id", Value::Int(1)),
                ("event_id", Value::Int(1)),
                ("minutes", Value::Int(10)),
                ("method", Value::Int(1)),
            ],
        );
        empty_table(
            phone,
            ATTENDEES_URI,
            &[
                ("_id", Value::Int(1)),
                ("event_id", Value::Int(1)),
                ("attendeeStatus", Value::Int(1)),
                ("attendeeRelationship", Value::Int(1)),
                ("attendeeType", Value::Int(1)),
                ("attendeeName", Value::Null),
                ("attendeeEmail", Value::Null),
            ],
        );
    }

    fn seed_basic_all(phone: &FakePhone) {
        seed_empty_all(phone);
        phone.put_row(
            SMS_URI,
            &[
                ("_id", Value::Int(1)),
                ("date", Value::Int(SAMPLE_TIME_MS)),
                ("type", Value::Int(1)),
                ("thread_id", Value::Int(1)),
                ("read", Value::Int(1)),
                ("address", Value::Text("+10000000001".into())),
                ("body", Value::Text("hello".into())),
            ],
        );
        phone.put_row(
            CONVERSATIONS_URI,
            &[
                ("_id", Value::Int(1)),
                ("recipient_ids", Value::Text("1".into())),
            ],
        );
        phone.put_row(
            CANONICAL_URI,
            &[
                ("_id", Value::Int(1)),
                ("address", Value::Text("+10000000001".into())),
            ],
        );
        phone.put_row(
            MMS_URI,
            &[
                ("_id", Value::Int(10)),
                ("date", Value::Int(SAMPLE_TIME_MS / 1000)),
                ("msg_box", Value::Int(1)),
                ("thread_id", Value::Int(1)),
                ("read", Value::Int(1)),
                ("m_type", Value::Int(132)),
                ("sub_cs", Value::Null),
                ("sub", Value::Null),
            ],
        );
        phone.put_row(
            MMS_PART_URI,
            &[
                ("_id", Value::Int(100)),
                ("mid", Value::Int(10)),
                ("seq", Value::Int(0)),
                ("chset", Value::Null),
                ("ct", Value::Text("image/png".into())),
                ("name", Value::Text("pic.png".into())),
                ("cl", Value::Null),
                ("text", Value::Null),
            ],
        );
        phone.put_item("content://mms/part/100", b"\x89PNG-pic-bytes");

        phone.put_row(
            CONTACTS_URI,
            &[
                ("_id", Value::Int(1)),
                ("starred", Value::Int(1)),
                ("photo_id", Value::Int(50)),
                ("photo_file_id", Value::Int(60)),
                ("display_name", Value::Text("Ada".into())),
            ],
        );
        phone.put_row(
            DATA_URI,
            &[
                ("_id", Value::Int(1)),
                ("contact_id", Value::Int(1)),
                ("raw_contact_id", Value::Int(1)),
                ("name_raw_contact_id", Value::Int(1)),
                ("is_primary", Value::Int(1)),
                ("is_super_primary", Value::Int(0)),
                (
                    "mimetype",
                    Value::Text("vnd.android.cursor.item/phone_v2".into()),
                ),
                ("data1", Value::Text("+10000000001".into())),
                ("data2", Value::Text("2".into())),
            ],
        );
        phone.put_item(
            "content://com.android.contacts/display_photo/60",
            b"\xff\xd8\xffPHOTO",
        );

        phone.put_row(
            CALLS_URI,
            &[
                ("_id", Value::Int(1)),
                ("date", Value::Int(SAMPLE_TIME_MS)),
                ("duration", Value::Int(45)),
                ("type", Value::Int(1)),
                ("presentation", Value::Int(1)),
                ("features", Value::Int(0)),
                ("is_read", Value::Int(1)),
                ("number", Value::Text("+10000000001".into())),
            ],
        );

        phone.put_row(
            CALENDARS_URI,
            &[
                ("_id", Value::Int(1)),
                ("deleted", Value::Int(0)),
                ("calendar_displayName", Value::Text("Personal".into())),
                ("calendar_timezone", Value::Text("UTC".into())),
            ],
        );
        phone.put_row(
            EVENTS_URI,
            &[
                ("_id", Value::Int(1)),
                ("calendar_id", Value::Int(1)),
                ("dtstart", Value::Int(SAMPLE_TIME_MS)),
                ("dtend", Value::Int(SAMPLE_TIME_MS + 3_600_000)),
                ("allDay", Value::Int(0)),
                ("eventStatus", Value::Int(1)),
                ("availability", Value::Int(0)),
                ("accessLevel", Value::Int(0)),
                ("deleted", Value::Int(0)),
                ("title", Value::Text("Meeting".into())),
                ("eventTimezone", Value::Text("UTC".into())),
            ],
        );
    }

    fn read_jsonl<T: for<'de> Deserialize<'de>>(path: &Path) -> Vec<T> {
        let text = fs::read_to_string(path).unwrap();
        text.lines()
            .filter(|l| !l.is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn attachment_reads(phone: &FakePhone, part_id: i64) -> usize {
        let needle = format!("content read --uri 'content://mms/part/{part_id}'");
        phone
            .query_log()
            .iter()
            .filter(|q| String::from_utf8_lossy(q).contains(&needle))
            .count()
    }

    #[test]
    fn saves_all_four_kinds_with_matching_contents_and_cleans_unfinished() {
        let phone = FakePhone::start();
        seed_basic_all(&phone);
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new(phone.addr());

        let mut results = Vec::new();
        let mut updates = Vec::new();
        save_personal(
            &server,
            phone.serial(),
            dir.path(),
            "100",
            &[
                PersonalKind::Calendar,
                PersonalKind::Messages,
                PersonalKind::Messages,
                PersonalKind::Contacts,
                PersonalKind::Calls,
            ],
            &mut results,
            &mut |p| updates.push(p.clone()),
        )
        .unwrap();

        assert_eq!(results.len(), 4);
        assert_eq!(results[0].kind, PersonalKind::Messages);
        assert_eq!(results[0].saved, Some(2));
        assert_eq!(results[0].attachments, 1);
        assert_eq!(results[1].kind, PersonalKind::Contacts);
        assert_eq!(results[1].saved, Some(1));
        assert_eq!(results[2].kind, PersonalKind::Calls);
        assert_eq!(results[2].saved, Some(1));
        assert_eq!(results[3].kind, PersonalKind::Calendar);
        assert_eq!(results[3].saved, Some(1));
        assert!(results
            .iter()
            .all(|r| r.refused.is_none() && r.problems.is_empty()));
        assert!(!dir.path().join("Unfinished").exists());

        let personal = dir.path().join("Personal");
        let saved_msgs: Vec<messages::Message> = read_jsonl(&personal.join("messages.jsonl"));
        let mut expected_msgs = messages::read_messages(&server, phone.serial(), &mut |_, _| {})
            .unwrap()
            .items;
        let expected_hash = sha256_hex(b"\x89PNG-pic-bytes");
        let rel = format!("attachments/{expected_hash}.png");
        expected_msgs[1].attachments[0].file = Some(rel.clone());
        assert_eq!(saved_msgs, expected_msgs);
        assert_eq!(fs::read(personal.join(&rel)).unwrap(), b"\x89PNG-pic-bytes");

        let saved_contacts: Vec<contacts::Contact> = read_jsonl(&personal.join("contacts.jsonl"));
        let expected_contacts = contacts::read_contacts(&server, phone.serial())
            .unwrap()
            .items;
        assert_eq!(saved_contacts, expected_contacts);
        let vcf = fs::read_to_string(personal.join("contacts.vcf")).unwrap();
        assert!(vcf.contains("FN:Ada\r\n"));
        assert!(vcf.contains("PHOTO;ENCODING=b;TYPE=JPEG:"));

        let saved_calls: Vec<calls::Call> = read_jsonl(&personal.join("calls.jsonl"));
        let expected_calls = calls::read_calls(&server, phone.serial()).unwrap().items;
        assert_eq!(saved_calls, expected_calls);

        let cal_val: serde_json::Value =
            serde_json::from_slice(&fs::read(personal.join("calendar.json")).unwrap()).unwrap();
        let expected_cal = calendar::read_calendars(&server, phone.serial()).unwrap();
        assert_eq!(
            cal_val,
            serde_json::json!({
                "calendars": expected_cal.calendars,
                "events": expected_cal.events,
            })
        );
        let ics = fs::read_to_string(personal.join("calendar.ics")).unwrap();
        assert!(ics.contains("SUMMARY:Meeting\r\n"));
    }

    #[test]
    fn second_unchanged_run_creates_no_older_version_and_skips_attachment_read() {
        let phone = FakePhone::start();
        seed_basic_all(&phone);
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new(phone.addr());

        let mut first = Vec::new();
        save_personal(
            &server,
            phone.serial(),
            dir.path(),
            "100",
            &PersonalKind::ALL,
            &mut first,
            &mut |_| {},
        )
        .unwrap();
        let reads_after_first = attachment_reads(&phone, 100);
        assert!(reads_after_first > 0);

        let old_time = UNIX_EPOCH + Duration::from_secs(1_500_000_000);
        let personal = dir.path().join("Personal");
        let files = [
            "messages.jsonl",
            "contacts.jsonl",
            "contacts.vcf",
            "calls.jsonl",
            "calendar.json",
            "calendar.ics",
        ];
        for name in files {
            File::options()
                .write(true)
                .open(personal.join(name))
                .unwrap()
                .set_modified(old_time)
                .unwrap();
        }

        let mut second = Vec::new();
        save_personal(
            &server,
            phone.serial(),
            dir.path(),
            "200",
            &PersonalKind::ALL,
            &mut second,
            &mut |_| {},
        )
        .unwrap();
        assert!(!dir.path().join("Older versions").exists());
        assert_eq!(attachment_reads(&phone, 100), reads_after_first);
        for name in files {
            assert_eq!(
                fs::metadata(personal.join(name))
                    .unwrap()
                    .modified()
                    .unwrap(),
                old_time,
                "{name} was rewritten"
            );
        }
    }

    #[test]
    fn changed_messages_move_old_list_to_older_versions_and_keep_old_attachment() {
        let phone = FakePhone::start();
        seed_basic_all(&phone);
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new(phone.addr());

        let mut first = Vec::new();
        save_personal(
            &server,
            phone.serial(),
            dir.path(),
            "100",
            &[PersonalKind::Messages],
            &mut first,
            &mut |_| {},
        )
        .unwrap();
        let msg_path = dir.path().join("Personal/messages.jsonl");
        let old_bytes = fs::read(&msg_path).unwrap();
        let att_rel = format!(
            "Personal/attachments/{}.png",
            sha256_hex(b"\x89PNG-pic-bytes")
        );
        assert!(dir.path().join(&att_rel).exists());

        phone.remove_row(MMS_URI, 10);
        phone.put_row(
            SMS_URI,
            &[
                ("_id", Value::Int(2)),
                ("date", Value::Int(SAMPLE_TIME_MS + 1000)),
                ("type", Value::Int(2)),
                ("thread_id", Value::Int(1)),
                ("read", Value::Int(1)),
                ("address", Value::Text("+10000000002".into())),
                ("body", Value::Text("new".into())),
            ],
        );

        let mut second = Vec::new();
        save_personal(
            &server,
            phone.serial(),
            dir.path(),
            "200",
            &[PersonalKind::Messages],
            &mut second,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(
            fs::read(
                dir.path()
                    .join("Older versions/200/Personal/messages.jsonl")
            )
            .unwrap(),
            old_bytes
        );
        assert!(dir.path().join(&att_rel).exists());
        let saved: Vec<messages::Message> = read_jsonl(&msg_path);
        assert_eq!(saved.len(), 2);
        assert!(saved.iter().any(|m| m.text.as_deref() == Some("new")));
    }

    #[test]
    fn refused_contacts_leaves_existing_vcf_and_saves_other_kinds() {
        let phone = FakePhone::start();
        seed_basic_all(&phone);
        let dir = tempfile::tempdir().unwrap();
        let personal = dir.path().join("Personal");
        fs::create_dir_all(&personal).unwrap();
        fs::write(personal.join("contacts.vcf"), b"KEEP-ME").unwrap();
        phone.refuse_provider(CONTACTS_URI);

        let mut results = Vec::new();
        save_personal(
            &Server::new(phone.addr()),
            phone.serial(),
            dir.path(),
            "100",
            &PersonalKind::ALL,
            &mut results,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(fs::read(personal.join("contacts.vcf")).unwrap(), b"KEEP-ME");
        assert_eq!(results[1].kind, PersonalKind::Contacts);
        assert_eq!(results[1].saved, None);
        assert_eq!(
            results[1].refused.as_deref(),
            Some("Android would not let Moota read this list")
        );
        assert_eq!(results[0].saved, Some(2));
        assert_eq!(results[2].saved, Some(1));
        assert_eq!(results[3].saved, Some(1));
    }

    #[test]
    fn refused_attachment_and_photo_save_the_rest_with_counted_problems() {
        let phone = FakePhone::start();
        seed_basic_all(&phone);
        phone.put_row(
            MMS_PART_URI,
            &[
                ("_id", Value::Int(101)),
                ("mid", Value::Int(10)),
                ("seq", Value::Int(1)),
                ("chset", Value::Null),
                ("ct", Value::Text("image/jpeg".into())),
                ("name", Value::Text("blocked.jpg".into())),
                ("cl", Value::Null),
                ("text", Value::Null),
            ],
        );
        phone.put_item("content://mms/part/101", b"blocked");
        phone.refuse_provider("content://mms/part/101");
        phone.refuse_provider("content://com.android.contacts/display_photo/60");
        phone.refuse_provider("content://com.android.contacts/data/50");

        let dir = tempfile::tempdir().unwrap();
        let mut results = Vec::new();
        save_personal(
            &Server::new(phone.addr()),
            phone.serial(),
            dir.path(),
            "100",
            &[PersonalKind::Messages, PersonalKind::Contacts],
            &mut results,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(results[0].attachments, 1);
        assert_eq!(
            results[0].problems,
            vec!["1 message attachment could not be copied."]
        );
        let msgs: Vec<messages::Message> = read_jsonl(&dir.path().join("Personal/messages.jsonl"));
        assert!(msgs[1].attachments[0].file.is_some());
        assert_eq!(msgs[1].attachments[1].file, None);

        assert_eq!(results[1].saved, Some(1));
        assert_eq!(
            results[1].problems,
            vec!["1 contact photo could not be copied."]
        );
    }

    #[test]
    fn stop_mid_attachments_resumes_only_remaining_and_lost_keeps_earlier_results() {
        let phone = FakePhone::start();
        seed_basic_all(&phone);
        phone.put_row(
            MMS_PART_URI,
            &[
                ("_id", Value::Int(101)),
                ("mid", Value::Int(10)),
                ("seq", Value::Int(1)),
                ("chset", Value::Null),
                ("ct", Value::Text("image/jpeg".into())),
                ("name", Value::Text("second.jpg".into())),
                ("cl", Value::Null),
                ("text", Value::Null),
            ],
        );
        phone.put_item("content://mms/part/101", b"second-bytes");

        let dir = tempfile::tempdir().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let server = Server::new(phone.addr()).with_stop(stop);
        let mut results = Vec::new();
        let err = save_personal(
            &server,
            phone.serial(),
            dir.path(),
            "100",
            &[PersonalKind::Messages],
            &mut results,
            &mut |p| {
                if p.kind == PersonalKind::Messages && p.done == Some(1) && p.total == Some(2) {
                    stop_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            },
        )
        .unwrap_err();
        assert!(matches!(err.downcast_ref::<Error>(), Some(Error::Stopped)));
        assert!(!dir.path().join("Personal/messages.jsonl").exists());
        let first_reads = attachment_reads(&phone, 100);
        assert!(first_reads > 0);
        assert_eq!(attachment_reads(&phone, 101), 0);

        let mut resumed = Vec::new();
        save_personal(
            &Server::new(phone.addr()),
            phone.serial(),
            dir.path(),
            "200",
            &[PersonalKind::Messages],
            &mut resumed,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(attachment_reads(&phone, 100), first_reads);
        assert!(attachment_reads(&phone, 101) > 0);
        assert_eq!(resumed[0].attachments, 2);

        // Lost on Calls keeps earlier Messages result and returns downcastable Lost.
        let dir2 = tempfile::tempdir().unwrap();
        phone.set_cut_query(CALLS_URI, true);
        let mut partial = Vec::new();
        let lost = save_personal(
            &Server::new(phone.addr()),
            phone.serial(),
            dir2.path(),
            "100",
            &[PersonalKind::Messages, PersonalKind::Calls],
            &mut partial,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(matches!(lost.downcast_ref::<Error>(), Some(Error::Lost(_))));
        assert_eq!(partial.len(), 1);
        assert_eq!(partial[0].kind, PersonalKind::Messages);
    }

    #[test]
    fn replaces_damaged_attachment_and_keeps_damaged_copy_in_older_versions() {
        let phone = FakePhone::start();
        seed_basic_all(&phone);
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new(phone.addr());

        let mut first = Vec::new();
        save_personal(
            &server,
            phone.serial(),
            dir.path(),
            "100",
            &[PersonalKind::Messages],
            &mut first,
            &mut |_| {},
        )
        .unwrap();
        let name = format!("{}.png", sha256_hex(b"\x89PNG-pic-bytes"));
        let target = dir.path().join("Personal/attachments").join(&name);
        // Same length as the real picture, so only its checksum gives it away.
        fs::write(&target, b"\x89PNG-bad-bytes").unwrap();

        let mut second = Vec::new();
        save_personal(
            &server,
            phone.serial(),
            dir.path(),
            "200",
            &[PersonalKind::Messages],
            &mut second,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"\x89PNG-pic-bytes");
        assert_eq!(
            fs::read(
                dir.path()
                    .join("Older versions/200/Personal/attachments")
                    .join(&name)
            )
            .unwrap(),
            b"\x89PNG-bad-bytes"
        );
    }

    #[test]
    fn sanitizes_hostile_content_types_names_and_index_entries() {
        assert_eq!(ext_for_content_type("image/png/../../evil"), "bin");
        assert_eq!(ext_for_content_type("../../x"), "bin");
        assert_eq!(ext_for_content_type("C:\\x.exe"), "bin");
        assert_eq!(ext_for_content_type("image/png\r\nevil"), "bin");
        assert_eq!(ext_for_content_type("audio/mp4; charset=utf-8"), "m4a");
        assert_eq!(ext_for_content_type("text/x-vcard"), "vcf");
        assert_eq!(is_safe_attachment_rel("attachments/../../x"), None);
        assert_eq!(is_safe_attachment_rel("/etc/passwd"), None);

        let phone = FakePhone::start();
        seed_basic_all(&phone);
        phone.put_row(
            MMS_PART_URI,
            &[
                ("_id", Value::Int(100)),
                ("mid", Value::Int(10)),
                ("seq", Value::Int(0)),
                ("chset", Value::Null),
                ("ct", Value::Text("image/png/../../evil".into())),
                ("name", Value::Text("../../evil.exe".into())),
                ("cl", Value::Null),
                ("text", Value::Null),
            ],
        );

        let dir = tempfile::tempdir().unwrap();
        let personal = dir.path().join("Personal");
        fs::create_dir_all(&personal).unwrap();
        let bad_entries = concat!(
            "{\"message\":10,\"date\":1767225600000,\"part\":100,\"contentType\":\"image/png/../../evil\",\"name\":\"../../evil.exe\",\"file\":\"attachments/../../x\"}\n",
            "{\"message\":10,\"date\":1767225600000,\"part\":100,\"contentType\":\"image/png/../../evil\",\"name\":\"../../evil.exe\",\"file\":\"/abs/path.png\"}\n",
        );
        fs::write(personal.join("attachments.jsonl"), bad_entries).unwrap();

        let mut results = Vec::new();
        save_personal(
            &Server::new(phone.addr()),
            phone.serial(),
            dir.path(),
            "100",
            &[PersonalKind::Messages],
            &mut results,
            &mut |_| {},
        )
        .unwrap();
        let expected_rel = format!("attachments/{}.bin", sha256_hex(b"\x89PNG-pic-bytes"));
        let msgs: Vec<messages::Message> = read_jsonl(&personal.join("messages.jsonl"));
        assert_eq!(
            msgs[1].attachments[0].file.as_deref(),
            Some(expected_rel.as_str())
        );
        assert!(personal.join(&expected_rel).exists());
        assert!(attachment_reads(&phone, 100) > 0);
    }

    #[test]
    fn two_messages_with_same_picture_share_one_file() {
        let phone = FakePhone::start();
        seed_basic_all(&phone);
        phone.put_row(
            MMS_URI,
            &[
                ("_id", Value::Int(11)),
                ("date", Value::Int(SAMPLE_TIME_MS / 1000 + 1)),
                ("msg_box", Value::Int(1)),
                ("thread_id", Value::Int(1)),
                ("read", Value::Int(1)),
                ("m_type", Value::Int(132)),
                ("sub_cs", Value::Null),
                ("sub", Value::Null),
            ],
        );
        phone.put_row(
            MMS_PART_URI,
            &[
                ("_id", Value::Int(101)),
                ("mid", Value::Int(11)),
                ("seq", Value::Int(0)),
                ("chset", Value::Null),
                ("ct", Value::Text("image/png".into())),
                ("name", Value::Text("copy.png".into())),
                ("cl", Value::Null),
                ("text", Value::Null),
            ],
        );
        phone.put_item("content://mms/part/101", b"\x89PNG-pic-bytes");

        let dir = tempfile::tempdir().unwrap();
        let mut results = Vec::new();
        save_personal(
            &Server::new(phone.addr()),
            phone.serial(),
            dir.path(),
            "100",
            &[PersonalKind::Messages],
            &mut results,
            &mut |_| {},
        )
        .unwrap();
        let msgs: Vec<messages::Message> = read_jsonl(&dir.path().join("Personal/messages.jsonl"));
        assert_eq!(msgs[1].attachments[0].file, msgs[2].attachments[0].file);
        let count = fs::read_dir(dir.path().join("Personal/attachments"))
            .unwrap()
            .count();
        assert_eq!(count, 1);
    }

    #[test]
    fn empty_lists_skip_creating_files_and_replace_existing_ones() {
        let phone = FakePhone::start();
        seed_empty_all(&phone);
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new(phone.addr());

        let mut first = Vec::new();
        save_personal(
            &server,
            phone.serial(),
            dir.path(),
            "100",
            &PersonalKind::ALL,
            &mut first,
            &mut |_| {},
        )
        .unwrap();
        assert!(!dir.path().join("Personal").exists());

        let personal = dir.path().join("Personal");
        fs::create_dir_all(&personal).unwrap();
        for name in [
            "messages.jsonl",
            "contacts.jsonl",
            "contacts.vcf",
            "calls.jsonl",
            "calendar.json",
            "calendar.ics",
        ] {
            fs::write(personal.join(name), b"old").unwrap();
        }

        let mut second = Vec::new();
        save_personal(
            &server,
            phone.serial(),
            dir.path(),
            "200",
            &PersonalKind::ALL,
            &mut second,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(fs::read(personal.join("messages.jsonl")).unwrap(), b"");
        assert_eq!(fs::read(personal.join("contacts.jsonl")).unwrap(), b"");
        assert_eq!(fs::read(personal.join("contacts.vcf")).unwrap(), b"");
        assert_eq!(fs::read(personal.join("calls.jsonl")).unwrap(), b"");
        assert_eq!(
            fs::read(personal.join("calendar.json")).unwrap(),
            br#"{"calendars":[],"events":[]}"#
        );
        let ics = fs::read_to_string(personal.join("calendar.ics")).unwrap();
        assert!(ics.contains("BEGIN:VCALENDAR\r\n"));
        assert!(!ics.contains("BEGIN:VEVENT\r\n"));
        for name in [
            "messages.jsonl",
            "contacts.jsonl",
            "contacts.vcf",
            "calls.jsonl",
            "calendar.json",
            "calendar.ics",
        ] {
            assert_eq!(
                fs::read(dir.path().join("Older versions/200/Personal").join(name)).unwrap(),
                b"old"
            );
        }
    }

    fn run_all(phone: &FakePhone, folder: &Path, stamp: &str) -> Vec<PersonalResult> {
        let mut results = Vec::new();
        save_personal(
            &Server::new(phone.addr()),
            phone.serial(),
            folder,
            stamp,
            &PersonalKind::ALL,
            &mut results,
            &mut |_| {},
        )
        .unwrap();
        results
    }

    #[test]
    fn saves_changes_that_leave_every_file_the_same_length() {
        let phone = FakePhone::start();
        seed_basic_all(&phone);
        let dir = tempfile::tempdir().unwrap();
        run_all(&phone, dir.path(), "100");

        phone.put_row(
            CALLS_URI,
            &[
                ("_id", Value::Int(1)),
                ("date", Value::Int(SAMPLE_TIME_MS)),
                ("duration", Value::Int(46)),
                ("type", Value::Int(1)),
                ("presentation", Value::Int(1)),
                ("features", Value::Int(0)),
                ("is_read", Value::Int(1)),
                ("number", Value::Text("+10000000001".into())),
                ("post_dial_digits", Value::Null),
                ("via_number", Value::Null),
                ("name", Value::Null),
                ("numberlabel", Value::Null),
                ("countryiso", Value::Null),
                ("geocoded_location", Value::Null),
                ("subscription_id", Value::Null),
            ],
        );
        phone.put_row(
            EVENTS_URI,
            &[
                ("_id", Value::Int(1)),
                ("calendar_id", Value::Int(1)),
                ("dtstart", Value::Int(SAMPLE_TIME_MS)),
                ("dtend", Value::Int(SAMPLE_TIME_MS + 3_600_000)),
                ("allDay", Value::Int(0)),
                ("eventStatus", Value::Int(1)),
                ("availability", Value::Int(0)),
                ("accessLevel", Value::Int(0)),
                ("deleted", Value::Int(0)),
                ("title", Value::Text("Meetinh".into())),
                ("eventTimezone", Value::Text("UTC".into())),
            ],
        );
        run_all(&phone, dir.path(), "200");

        let personal = dir.path().join("Personal");
        let older = dir.path().join("Older versions/200/Personal");
        for name in ["calls.jsonl", "calendar.json", "calendar.ics"] {
            assert_eq!(
                fs::metadata(personal.join(name)).unwrap().len(),
                fs::metadata(older.join(name)).unwrap().len(),
                "{name}"
            );
        }
        let calls: Vec<calls::Call> = read_jsonl(&personal.join("calls.jsonl"));
        assert_eq!(calls[0].duration, 46);
        let ics = fs::read_to_string(personal.join("calendar.ics")).unwrap();
        assert!(ics.contains("SUMMARY:Meetinh\r\n"));
    }

    #[test]
    fn every_refused_list_is_reported_and_keeps_its_old_files() {
        for (kind, uris, names) in [
            (
                PersonalKind::Messages,
                &[SMS_URI, MMS_URI][..],
                &["messages.jsonl"][..],
            ),
            (
                PersonalKind::Contacts,
                &[CONTACTS_URI][..],
                &["contacts.jsonl", "contacts.vcf"][..],
            ),
            (PersonalKind::Calls, &[CALLS_URI][..], &["calls.jsonl"][..]),
            (
                PersonalKind::Calendar,
                &[CALENDARS_URI, EVENTS_URI][..],
                &["calendar.json", "calendar.ics"][..],
            ),
        ] {
            let phone = FakePhone::start();
            seed_basic_all(&phone);
            let dir = tempfile::tempdir().unwrap();
            let personal = dir.path().join("Personal");
            fs::create_dir_all(&personal).unwrap();
            for name in names {
                fs::write(personal.join(name), b"KEEP-ME").unwrap();
            }
            for uri in uris {
                phone.refuse_provider(uri);
            }

            for result in run_all(&phone, dir.path(), "100") {
                assert_eq!(result.refused.is_some(), result.kind == kind);
                assert_eq!(result.saved.is_none(), result.kind == kind);
            }
            for name in names {
                assert_eq!(fs::read(personal.join(name)).unwrap(), b"KEEP-ME", "{name}");
            }
        }
    }

    #[test]
    fn index_entry_pointing_outside_the_attachments_is_never_used() {
        // The file named here exists and has the right hash, so only the path check refuses it.
        let dir = tempfile::tempdir().unwrap();
        let personal = dir.path().join("Personal");
        fs::create_dir_all(personal.join("attachments")).unwrap();
        let hash = sha256_hex(b"outside");
        fs::write(personal.join(format!("{hash}.png")), b"outside").unwrap();
        let rel = format!("attachments/../{hash}.png");
        let line = format!(
            "{{\"message\":1,\"date\":2,\"part\":3,\"contentType\":\"image/png\",\"name\":null,\"file\":\"{rel}\"}}\n"
        );
        fs::write(personal.join(ATTACHMENTS_INDEX), line).unwrap();
        let index = read_attachment_index(&personal.join(ATTACHMENTS_INDEX)).unwrap();
        assert!(index.is_empty());

        let key = AttachmentKey {
            message: 1,
            date: serde_json::from_str("2").unwrap(),
            part: 3,
            content_type: "image/png".into(),
            name: None,
        };
        let index = HashMap::from([(key, rel)]);
        let key = index.keys().next().unwrap();
        assert_eq!(find_valid_indexed_file(&personal, &index, key), None);
    }

    #[test]
    fn stop_works_while_checking_attachments_that_are_already_saved() {
        let phone = FakePhone::start();
        seed_basic_all(&phone);
        phone.put_row(
            MMS_PART_URI,
            &[
                ("_id", Value::Int(101)),
                ("mid", Value::Int(10)),
                ("seq", Value::Int(1)),
                ("chset", Value::Null),
                ("ct", Value::Text("image/jpeg".into())),
                ("name", Value::Text("second.jpg".into())),
                ("cl", Value::Null),
                ("text", Value::Null),
            ],
        );
        phone.put_item("content://mms/part/101", b"second-bytes");
        let dir = tempfile::tempdir().unwrap();
        run_all(&phone, dir.path(), "100");

        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let mut seen = Vec::new();
        let err = save_personal(
            &Server::new(phone.addr()).with_stop(stop),
            phone.serial(),
            dir.path(),
            "200",
            &[PersonalKind::Messages],
            &mut Vec::new(),
            &mut |p| {
                seen.extend(p.done);
                if p.done == Some(1) {
                    flag.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            },
        )
        .unwrap_err();
        assert!(matches!(err.downcast_ref::<Error>(), Some(Error::Stopped)));
        assert_eq!(seen, [1]);
    }

    #[test]
    fn one_refused_message_list_is_named_as_missing() {
        let phone = FakePhone::start();
        seed_basic_all(&phone);
        phone.refuse_provider(SMS_URI);
        let dir = tempfile::tempdir().unwrap();
        let results = run_all(&phone, dir.path(), "100");
        let messages = results
            .iter()
            .find(|result| result.kind == PersonalKind::Messages)
            .unwrap();
        assert!(messages.refused.is_none());
        assert!(messages
            .problems
            .iter()
            .any(|problem| problem.contains("Text messages could not be read")));
        assert!(messages.saved.is_some());
    }

    #[test]
    fn index_line_cut_short_by_a_crash_does_not_spoil_the_next_entry() {
        let phone = FakePhone::start();
        seed_basic_all(&phone);
        let dir = tempfile::tempdir().unwrap();
        let personal = dir.path().join("Personal");
        fs::create_dir_all(&personal).unwrap();
        fs::write(personal.join("attachments.jsonl"), b"{\"message\":10,\"da").unwrap();

        run_all(&phone, dir.path(), "100");
        let reads = attachment_reads(&phone, 100);
        run_all(&phone, dir.path(), "200");
        assert_eq!(attachment_reads(&phone, 100), reads);
    }

    #[test]
    fn reports_what_the_calendar_export_had_to_leave_out() {
        let phone = FakePhone::start();
        seed_basic_all(&phone);
        phone.put_row(
            EVENTS_URI,
            &[
                ("_id", Value::Int(1)),
                ("calendar_id", Value::Int(1)),
                ("dtstart", Value::Int(1_767_225_600_000)),
                ("rrule", Value::Text("NONSENSE".into())),
            ],
        );
        let dir = tempfile::tempdir().unwrap();
        let results = run_all(&phone, dir.path(), "100");
        assert_eq!(results[3].saved, Some(1));
        assert_eq!(
            results[3].problems,
            ["1 calendar repeat rule could not be saved safely."]
        );
    }

    #[test]
    fn secrets_never_appear_in_results_problems_or_errors() {
        let phone = FakePhone::start();
        seed_empty_all(&phone);
        phone.put_row(
            SMS_URI,
            &[
                ("_id", Value::Int(1)),
                ("date", Value::Null),
                ("type", Value::Int(1)),
                ("thread_id", Value::Int(1)),
                ("read", Value::Int(1)),
                ("address", Value::Text("+19990009999".into())),
                ("body", Value::Text("SECRET_MSG_TOKEN".into())),
            ],
        );
        phone.put_row(
            CONTACTS_URI,
            &[
                ("_id", Value::Int(1)),
                ("starred", Value::Int(0)),
                ("photo_id", Value::Null),
                ("photo_file_id", Value::Null),
                ("display_name", Value::Text("SECRET_CONTACT_TOKEN".into())),
            ],
        );
        phone.put_row(
            CALENDARS_URI,
            &[
                ("_id", Value::Int(1)),
                ("deleted", Value::Int(0)),
                (
                    "calendar_displayName",
                    Value::Text("SECRET_CAL_TOKEN".into()),
                ),
            ],
        );
        phone.put_row(
            EVENTS_URI,
            &[
                ("_id", Value::Int(1)),
                ("calendar_id", Value::Int(1)),
                ("dtstart", Value::Null),
                ("deleted", Value::Int(0)),
                ("title", Value::Text("SECRET_EVENT_TOKEN".into())),
            ],
        );
        phone.refuse_provider(DATA_URI);

        let dir = tempfile::tempdir().unwrap();
        let mut results = Vec::new();
        save_personal(
            &Server::new(phone.addr()),
            phone.serial(),
            dir.path(),
            "100",
            &PersonalKind::ALL,
            &mut results,
            &mut |_| {},
        )
        .unwrap();
        let combined = serde_json::to_string(&results).unwrap();
        for secret in [
            "SECRET_MSG_TOKEN",
            "SECRET_CONTACT_TOKEN",
            "SECRET_CAL_TOKEN",
            "SECRET_EVENT_TOKEN",
            "+19990009999",
        ] {
            assert!(!combined.contains(secret), "leaked {secret}: {combined}");
        }
    }

    #[test]
    fn fails_when_attachment_index_is_a_folder_and_leaves_messages_untouched() {
        let phone = FakePhone::start();
        seed_basic_all(&phone);
        let dir = tempfile::tempdir().unwrap();
        let personal = dir.path().join("Personal");
        fs::create_dir_all(personal.join("attachments.jsonl")).unwrap();
        fs::write(personal.join("messages.jsonl"), b"KEEP-ME").unwrap();

        let mut results = Vec::new();
        let err = save_personal(
            &Server::new(phone.addr()),
            phone.serial(),
            dir.path(),
            "100",
            &[PersonalKind::Messages],
            &mut results,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("could not read the attachments index"));
        assert_eq!(
            fs::read(personal.join("messages.jsonl")).unwrap(),
            b"KEEP-ME"
        );
    }

    #[test]
    fn maps_every_supported_content_type_case_insensitively_with_parameters() {
        let cases = [
            ("image/jpeg", "jpg"),
            ("IMAGE/JPEG; charset=utf-8", "jpg"),
            ("image/jpg", "jpg"),
            ("image/png", "png"),
            ("Image/PNG; name=\"a.png\"", "png"),
            ("image/gif", "gif"),
            ("image/webp", "webp"),
            ("image/heic", "heic"),
            ("image/heif", "heif"),
            ("image/bmp", "bmp"),
            ("video/mp4", "mp4"),
            ("video/3gpp", "3gp"),
            ("AUDIO/3GPP; codecs=samr", "3gp"),
            ("video/webm", "webm"),
            ("audio/mpeg", "mp3"),
            ("audio/mp3", "mp3"),
            ("audio/mp4", "m4a"),
            ("audio/aac", "aac"),
            ("audio/amr", "amr"),
            ("audio/ogg", "ogg"),
            ("audio/wav", "wav"),
            ("audio/x-wav", "wav"),
            ("text/vcard", "vcf"),
            ("text/x-vcard; charset=UTF-8", "vcf"),
            ("text/calendar", "ics"),
            ("application/pdf", "pdf"),
            ("text/plain", "txt"),
            ("application/octet-stream", "bin"),
            ("", "bin"),
        ];
        for (content_type, expected) in cases {
            let got = ext_for_content_type(content_type);
            assert_eq!(got, expected, "content_type={content_type:?}");
            assert!(
                ALLOWED_EXTS.contains(&got),
                "extension {got:?} missing from ALLOWED_EXTS"
            );
        }
    }
}
