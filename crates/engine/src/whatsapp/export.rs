use super::{
    chats::{self, Message, MessageType},
    crypt::{self, Key},
    names::{self, ContactNames},
};
use crate::{backup, folder::FolderLock};
use anyhow::{bail, Context, Result};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

const INCREMENT_PREFIX: &str = "msgstore-increment";
const INCREMENT_NOTE: &str = "WhatsApp also saved newer messages in separate files that Moota cannot read yet, so the latest messages may be missing.";
const BACKUP_FOLDER_LIST_ERROR: &str =
    "Could not check the WhatsApp backup folder. Check folder access and try again.";

#[derive(Clone, Copy, Debug)]
pub struct Progress {
    pub chats_done: usize,
    pub chats_total: usize,
    pub messages_done: u64,
}
#[derive(Clone, Debug)]
pub struct Exported {
    pub chats: usize,
    pub messages: u64,
    pub media_linked: u64,
    pub media_missing: u64,
    pub messages_not_understood: u64,
    pub notes: Vec<String>,
    pub folder: PathBuf,
}

pub fn export(
    folder: &Path,
    encrypted_file: &Path,
    key: &Key,
    stamp: &str,
    stopped: Arc<AtomicBool>,
    mut progress: impl FnMut(Progress),
) -> Result<Exported> {
    validate_stamp(stamp)?;
    let _lock = FolderLock::take(folder)?;
    let unfinished = folder.join("Unfinished");
    let exports = folder.join("Exports");
    validate_directory_target(
        &unfinished,
        "Could not prepare the export. Check folder access and try again.",
    )?;
    validate_directory_target(
        &exports,
        "Could not create the export folder. Check folder access and try again.",
    )?;
    ensure_plain_directory(
        &unfinished,
        "Could not prepare the export. Check folder access and try again.",
    )?;
    crypt::clear_crash_leftovers(&unfinished)?;
    check_stop(&stopped)?;
    let loaded_names = names::load(folder, &stopped)?;
    let plain = crypt::decrypt(folder, encrypted_file, key, &stopped)?;
    let db = chats::open(&plain.path)?;
    let inspection = chats::inspect_data(&db, &loaded_names.names).map_err(|error| {
        if error.to_string() == "This version of WhatsApp is not supported yet." {
            error
        } else {
            anyhow::anyhow!("Could not read the WhatsApp database. Check the backup and try again.")
        }
    })?;
    let has_increments = match has_increment_files(encrypted_file) {
        Ok(found) => found,
        Err(error) => {
            drop(db);
            plain.remove()?;
            return Err(error);
        }
    };
    let mut base_notes = inspection.notes;
    if has_increments {
        base_notes.push(INCREMENT_NOTE.into());
    }
    if let Some(note) = loaded_names.note {
        base_notes.push(note.into());
    }
    let exports = folder.join("Exports");
    ensure_plain_directory(
        &exports,
        "Could not create the export folder. Check folder access and try again.",
    )?;
    let final_dir = exports.join(format!("WhatsApp {stamp}"));
    if fs::symlink_metadata(&final_dir).is_ok() {
        bail!("An export with this time already exists. Try again in a moment.");
    }
    let mut n = 0u64;
    let work = loop {
        let p = unfinished.join(format!("whatsapp-export-{n}"));
        n = n.checked_add(1).ok_or_else(|| {
            anyhow::anyhow!("Could not prepare the export. Check folder access and try again.")
        })?;
        match fs::create_dir(&p) {
            Ok(()) => break p,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(e)
                    .context("Could not prepare the export. Check folder access and try again.")
            }
        }
    };
    let result = build(
        &db,
        &inspection.chats,
        &loaded_names.names,
        &base_notes,
        inspection.message_count,
        &work,
        folder,
        encrypted_file,
        &stopped,
        &mut progress,
    );
    drop(db);
    if let Err(e) = plain.remove() {
        let _ = fs::remove_dir_all(&work);
        return Err(e);
    }
    if stopped.load(Ordering::SeqCst) {
        let _ = fs::remove_dir_all(&work);
        return Err(crate::adb::Error::Stopped.into());
    }
    let (chats, messages, linked, missing, unknown, notes) = match result {
        Ok(v) => v,
        Err(e) => {
            let _ = fs::remove_dir_all(&work);
            return Err(e);
        }
    };
    if stopped.load(Ordering::SeqCst) {
        let _ = fs::remove_dir_all(&work);
        return Err(crate::adb::Error::Stopped.into());
    }
    if fs::symlink_metadata(&final_dir).is_ok() {
        let _ = fs::remove_dir_all(&work);
        bail!("An export with this time already exists. Try again in a moment.");
    }
    if let Err(e) = fs::rename(&work, &final_dir) {
        let _ = fs::remove_dir_all(&work);
        return Err(e).context("Could not finish the export. Check folder access and try again.");
    }
    Ok(Exported {
        chats,
        messages,
        media_linked: linked,
        media_missing: missing,
        messages_not_understood: unknown,
        notes,
        folder: final_dir,
    })
}
#[allow(clippy::too_many_arguments)] // Keeps export counters and writers local to one streaming run.
fn build(
    db: &rusqlite::Connection,
    chats: &[chats::Chat],
    names: &ContactNames,
    base_notes: &[String],
    expected: u64,
    work: &Path,
    backup_folder: &Path,
    encrypted_file: &Path,
    stop: &AtomicBool,
    progress: &mut impl FnMut(Progress),
) -> Result<(usize, u64, u64, u64, u64, Vec<String>)> {
    let result = build_inner(
        db,
        chats,
        names,
        base_notes,
        expected,
        work,
        backup_folder,
        encrypted_file,
        stop,
        progress,
    );
    result.map_err(map_export_error)
}
fn map_export_error(error: anyhow::Error) -> anyhow::Error {
    if error
        .chain()
        .any(|cause| cause.downcast_ref::<std::io::Error>().is_some())
    {
        error.context(
            "Could not write the export. Check folder access and free space, then try again.",
        )
    } else {
        error
    }
}
#[allow(clippy::too_many_arguments)]
fn build_inner(
    db: &rusqlite::Connection,
    chats: &[chats::Chat],
    names: &ContactNames,
    base_notes: &[String],
    expected: u64,
    work: &Path,
    backup_folder: &Path,
    encrypted_file: &Path,
    stop: &AtomicBool,
    progress: &mut impl FnMut(Progress),
) -> Result<(usize, u64, u64, u64, u64, Vec<String>)> {
    let media = backup::read_catalog(&backup_folder.join("catalog.jsonl"))?;
    let business = is_business_backup(&media, backup_folder, encrypted_file);
    let mut index = html_file(&work.join("index.html"))?;
    head(&mut index, "WhatsApp chats")?;
    writeln!(
        index,
        "<h1>WhatsApp chats</h1><p>Times are shown in UTC.</p><ul>"
    )?;
    let mut done = 0u64;
    let mut linked = 0;
    let mut missing = 0;
    let mut unknown = 0;
    for (ci, chat) in chats.iter().enumerate() {
        check_stop(stop)?;
        let (page_count, chat_messages) = count_chat_and_pages(db, chat.id).map_err(|_| {
            anyhow::anyhow!("Could not read the WhatsApp database. Check the backup and try again.")
        })?;
        let title = chat.title.clone();
        let base = format!("chat-{}", ci + 1);
        let mut page = 1usize;
        let mut count = 0usize;
        let mut out = page_writer(work, &base, page, page_count, &title)?;
        chats::stream(db, chat.id, names, |m| {
            check_stop(stop)?;
            if count == 2000 {
                writeln!(
                    out,
                    "</main><p><a href=\"index.html\">All chats</a></p></body></html>"
                )?;
                finish(&mut out)?;
                page += 1;
                out = page_writer(work, &base, page, page_count, &title)?;
                count = 0;
            }
            count += 1;
            done += 1;
            render_message(
                &mut out,
                &m,
                &media,
                backup_folder,
                business,
                &mut linked,
                &mut missing,
                &mut unknown,
                Some((&title, chat.one_person)),
            )?;
            if done.is_multiple_of(500) {
                progress(Progress {
                    chats_done: ci,
                    chats_total: chats.len(),
                    messages_done: done,
                });
            }
            Ok(())
        })?;
        writeln!(
            out,
            "</main><p><a href=\"index.html\">All chats</a></p></body></html>"
        )?;
        finish(&mut out)?;
        writeln!(
            index,
            "<li><a href=\"{base}-1.html\">{}</a> — {} messages</li>",
            escape(&title),
            chat_messages
        )?;
        progress(Progress {
            chats_done: ci + 1,
            chats_total: chats.len(),
            messages_done: done,
        });
    }
    let orphan_count = count_orphans(db).map_err(|_| {
        anyhow::anyhow!("Could not read the WhatsApp database. Check the backup and try again.")
    })?;
    if orphan_count > 0 {
        let title = "Messages without a chat";
        let page_count = orphan_count.div_ceil(2000) as usize;
        let mut page = 1;
        let mut count = 0;
        let mut out = page_writer(work, "chat-orphans", page, page_count, title)?;
        chats::stream_orphans(db, names, |m| {
            check_stop(stop)?;
            if count == 2000 {
                writeln!(
                    out,
                    "</main><p><a href=\"index.html\">All chats</a></p></body></html>"
                )?;
                finish(&mut out)?;
                page += 1;
                out = page_writer(work, "chat-orphans", page, page_count, title)?;
                count = 0;
            }
            count += 1;
            done += 1;
            render_message(
                &mut out,
                &m,
                &media,
                backup_folder,
                business,
                &mut linked,
                &mut missing,
                &mut unknown,
                None,
            )?;
            if done.is_multiple_of(500) {
                progress(Progress {
                    chats_done: chats.len(),
                    chats_total: chats.len(),
                    messages_done: done,
                });
            }
            Ok(())
        })?;
        writeln!(
            out,
            "</main><p><a href=\"index.html\">All chats</a></p></body></html>"
        )?;
        finish(&mut out)?;
        writeln!(
            index,
            "<li><a href=\"chat-orphans-1.html\">Messages without a chat</a> — {orphan_count} message{}</li>",
            if orphan_count == 1 { "" } else { "s" }
        )?;
    }
    if done != expected {
        bail!("The message count changed while exporting. Check the backup and try again.");
    }
    writeln!(index, "</ul><h2>Totals</h2><ul><li>Messages: {done}</li><li>Media linked: {linked}</li><li>Media not in this backup: {missing}</li><li>Messages not understood: {unknown}</li></ul>")?;
    let mut notes = base_notes.to_vec();
    if orphan_count > 0 {
        notes.push(format!("{orphan_count} messages had no chat."));
    }
    if unknown > 0 {
        notes.push(format!(
            "{unknown} messages could not be shown by this version of Moota."
        ));
    }
    for note in &notes {
        writeln!(index, "<p>{}</p>", escape(note))?;
    }
    writeln!(index, "</body></html>")?;
    finish(&mut index)?;
    Ok((chats.len(), done, linked, missing, unknown, notes))
}
fn count_chat_and_pages(db: &rusqlite::Connection, id: i64) -> Result<(usize, u64)> {
    let count: i64 = db.query_row(
        "SELECT count(*) FROM message WHERE chat_row_id=?1",
        [id],
        |r| r.get(0),
    )?;
    let count = u64::try_from(count).unwrap_or(0);
    Ok((count.div_ceil(2000).max(1) as usize, count))
}
fn count_orphans(db: &rusqlite::Connection) -> Result<u64> {
    let count:i64=db.query_row("SELECT count(*) FROM message m WHERE m.chat_row_id IS NULL OR NOT EXISTS(SELECT 1 FROM chat c WHERE c._id=m.chat_row_id)",[],|r|r.get(0))?;
    Ok(u64::try_from(count).unwrap_or(0))
}
fn page_writer(
    work: &Path,
    base: &str,
    page: usize,
    total: usize,
    title: &str,
) -> Result<BufWriter<File>> {
    let mut f = html_file(&work.join(format!("{base}-{page}.html")))?;
    head(&mut f, title)?;
    writeln!(f, "<h1 dir=\"auto\">{}</h1><main>", escape(title))?;
    if total > 1 {
        for n in 1..=total {
            writeln!(f, "<a href=\"{base}-{n}.html\">Page {n}</a> ")?;
        }
    }
    Ok(f)
}
#[allow(clippy::too_many_arguments)] // These counters describe one streamed message render.
fn render_message(
    f: &mut impl Write,
    m: &Message,
    map: &HashMap<String, backup::Entry>,
    backup_folder: &Path,
    business: bool,
    linked: &mut u64,
    missing: &mut u64,
    unknown: &mut u64,
    chat_title: Option<(&str, bool)>,
) -> Result<()> {
    let author = if m.from_me {
        "You"
    } else {
        m.sender
            .as_deref()
            .or_else(|| {
                chat_title
                    .filter(|(_, one_person)| *one_person)
                    .map(|(title, _)| title)
            })
            .unwrap_or("Unknown sender")
    };
    let damaged = m.text_damaged || m.media.iter().any(|media| media.caption_damaged);
    if m.message_type == MessageType::Unknown || damaged {
        *unknown += 1;
    }
    let label = match m.message_type {
        MessageType::Contact => Some("Contact card"),
        MessageType::Location => Some("Location"),
        MessageType::Deleted => Some("Deleted message"),
        MessageType::System => Some("System message"),
        _ => None,
    };
    writeln!(f, "<article>")?;
    if m.message_type == MessageType::Unknown {
        writeln!(f, "<p>Message that Moota cannot show yet</p>")?;
    }
    writeln!(f, "<p dir=\"auto\">{}</p>", escape(author))?;
    if m.message_type == MessageType::Text && m.text.is_none() && m.media.is_empty() {
        writeln!(f, "<p>Message has no text or attachment.</p>")?;
    }
    if let Some(label) = label {
        writeln!(f, "<p>{label}</p>")?;
    }
    if let Some(q) = &m.quoted {
        writeln!(
            f,
            "<blockquote dir=\"auto\">{}</blockquote>",
            render_text(q)
        )?;
    }
    if let Some(timestamp) = m.timestamp_value.filter(|value| *value > 0) {
        writeln!(f, "<time>{}</time>", format_time(timestamp))?;
    } else {
        writeln!(f, "<p>Time not known</p>")?;
    }
    if let Some(text) = &m.text {
        writeln!(f, "<p dir=\"auto\">{}</p>", render_text(text))?;
    }
    if damaged {
        writeln!(f, "<p>Some of this message could not be read.</p>")?;
    }
    if matches!(
        m.message_type,
        MessageType::Image
            | MessageType::Gif
            | MessageType::Audio
            | MessageType::Video
            | MessageType::Document
            | MessageType::Sticker
    ) && m.media.is_empty()
    {
        writeln!(f, "<p>Not in this backup</p>")?;
        *missing += 1;
    }
    for media in &m.media {
        match media
            .file_path
            .as_deref()
            .and_then(|p| resolve_media(p, map, backup_folder, business))
        {
            Some(local) => {
                let url = escape_attr(&format!("../../Files/{}", url_local(&local)));
                let kind = match media.mime.as_deref().and_then(|m| m.as_bytes().get(..6)) {
                    Some(prefix) if prefix.eq_ignore_ascii_case(b"image/") => Some("image"),
                    Some(prefix) if prefix.eq_ignore_ascii_case(b"audio/") => Some("audio"),
                    Some(prefix) if prefix.eq_ignore_ascii_case(b"video/") => Some("video"),
                    _ => match m.message_type {
                        MessageType::Image | MessageType::Sticker => Some("image"),
                        MessageType::Gif | MessageType::Video => Some("video"),
                        MessageType::Audio => Some("audio"),
                        _ => None,
                    },
                };
                if kind == Some("image") {
                    writeln!(f, "<img src=\"{url}\" alt=\"WhatsApp image\">")?;
                } else if kind == Some("audio") {
                    writeln!(f, "<audio controls src=\"{url}\"></audio>")?;
                } else if kind == Some("video") {
                    writeln!(f, "<video controls src=\"{url}\"></video>")?;
                } else {
                    writeln!(f, "<a href=\"{url}\">Open attachment</a>")?;
                }
                *linked += 1;
            }
            None => {
                writeln!(f, "<p>Not in this backup</p>")?;
                *missing += 1;
            }
        }
        if let Some(caption) = &media.caption {
            writeln!(f, "<p dir=\"auto\">{}</p>", render_text(caption))?;
        }
    }
    writeln!(f, "</article>")?;
    Ok(())
}
fn resolve_media(
    path: &str,
    map: &HashMap<String, backup::Entry>,
    folder: &Path,
    business: bool,
) -> Option<String> {
    if path.contains('\\')
        || path.starts_with('/')
        || path
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == "..")
    {
        return None;
    }
    let (a, b) = if business {
        (
            format!("/storage/emulated/0/Android/media/com.whatsapp.w4b/WhatsApp Business/{path}"),
            format!("/storage/emulated/0/WhatsApp Business/{path}"),
        )
    } else {
        (
            format!("/storage/emulated/0/Android/media/com.whatsapp/WhatsApp/{path}"),
            format!("/storage/emulated/0/WhatsApp/{path}"),
        )
    };
    let entry = map.get(&a).or_else(|| map.get(&b))?;
    let root = folder.join("Files");
    let mut candidate = root.clone();
    for part in Path::new(&entry.local).components() {
        let std::path::Component::Normal(part) = part else {
            return None;
        };
        candidate.push(part);
        if fs::symlink_metadata(&candidate)
            .ok()?
            .file_type()
            .is_symlink()
        {
            return None;
        }
    }
    let actual = fs::metadata(&candidate).ok()?.len();
    (candidate.is_file() && actual == entry.size).then(|| entry.local.clone())
}
fn is_business_backup(map: &HashMap<String, backup::Entry>, folder: &Path, file: &Path) -> bool {
    let Ok(relative) = file.strip_prefix(folder.join("Files")) else {
        return false;
    };
    let mut parts = Vec::new();
    for component in relative.components() {
        let std::path::Component::Normal(part) = component else {
            return false;
        };
        let Some(part) = part.to_str() else {
            return false;
        };
        parts.push(part);
    }
    let local = parts.join("/");
    let mut saw_business = false;
    for (phone, entry) in map {
        if entry.local == local {
            if !phone.contains("WhatsApp Business") {
                // When deduplication shares one local across apps, stay on personal folders
                // so a personal chat can never link to a Business file.
                return false;
            }
            saw_business = true;
        }
    }
    saw_business
}
fn url_local(s: &str) -> String {
    s.split('/')
        .map(url_component)
        .collect::<Vec<_>>()
        .join("/")
}
fn url_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char)
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
fn render_text(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find(['h', 'H']) {
        out.push_str(&escape(&rest[..i]));
        let tail = &rest[i..];
        let bytes = tail.as_bytes();
        let is_http = bytes
            .get(..7)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"http://"))
            || bytes
                .get(..8)
                .is_some_and(|b| b.eq_ignore_ascii_case(b"https://"));
        if !is_http {
            out.push_str(&escape(&tail[..1]));
            rest = &tail[1..];
            continue;
        }
        let end = tail.find(char::is_whitespace).unwrap_or(tail.len());
        let raw = &tail[..end];
        let trimmed = raw.trim_end_matches(['.', ',', ';', ':', '!', '?', ')']);
        out.push_str(&format!(
            "<a rel=\"noopener noreferrer\" href=\"{}\">{}</a>{}",
            escape_attr(trimmed),
            escape(trimmed),
            escape(&raw[trimmed.len()..])
        ));
        rest = &tail[end..];
    }
    out.push_str(&escape(rest));
    out
}
fn escape(input: &str) -> String {
    let mut output = String::new();
    for c in input.chars() {
        match c {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&#39;"),
            '\0' => output.push('�'),
            _ => output.push(c),
        }
    }
    output
}
fn escape_attr(s: &str) -> String {
    escape(s)
}
fn html_file(path: &Path) -> Result<BufWriter<File>> {
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .context("Could not write the export. Check folder access and try again.")?;
    Ok(BufWriter::new(file))
}
fn head(f: &mut impl Write, title: &str) -> Result<()> {
    write!(f, "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src 'self' file:; media-src 'self' file:; style-src 'unsafe-inline'\"><title>{}</title><style>body{{font:1rem system-ui;max-width:52rem;margin:2rem auto;padding:0 1rem;color:#222;background:#fff}}article{{border-bottom:1px solid #aaa;padding:1rem 0}}article>p{{white-space:pre-wrap;overflow-wrap:anywhere}}time{{color:#666}}img,video{{max-width:100%}}@media(prefers-color-scheme:dark){{body{{color:#eee;background:#181818}}}}@media print{{body{{max-width:none;margin:0}}a{{color:inherit}}}}</style></head><body>", escape(title))?;
    Ok(())
}
fn finish(f: &mut BufWriter<File>) -> Result<()> {
    f.flush()?;
    f.get_ref().sync_all()?;
    Ok(())
}
fn has_increment_files(encrypted_file: &Path) -> Result<bool> {
    let folder = match encrypted_file.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let entries = fs::read_dir(folder).context(BACKUP_FOLDER_LIST_ERROR)?;
    let mut found = false;
    for entry in entries {
        let entry = entry.context(BACKUP_FOLDER_LIST_ERROR)?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name
            .as_bytes()
            .get(..INCREMENT_PREFIX.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(INCREMENT_PREFIX.as_bytes()))
        {
            found = true;
        }
    }
    Ok(found)
}
fn validate_stamp(stamp: &str) -> Result<()> {
    if stamp.is_empty()
        || stamp == "."
        || stamp == ".."
        || stamp.ends_with(['.', ' '])
        || stamp.chars().any(|c| {
            c.is_control() || matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
        })
    {
        bail!("The export time is not valid. Choose another time and try again.");
    }
    Ok(())
}
fn validate_directory_target(path: &Path, message: &str) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => bail!("{message}"),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => bail!("{message}"),
    }
}
fn ensure_plain_directory(path: &Path, message: &str) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => bail!("{message}"),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(path).map_err(|_| anyhow::anyhow!(message.to_string()))
        }
        Err(_) => bail!("{message}"),
    }
}
fn check_stop(stop: &AtomicBool) -> Result<()> {
    if stop.load(Ordering::SeqCst) {
        return Err(crate::adb::Error::Stopped.into());
    }
    Ok(())
}

fn format_time(milliseconds: i64) -> String {
    let seconds = milliseconds.div_euclid(1000);
    let days = seconds.div_euclid(86400);
    let day_seconds = seconds.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = year + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        day_seconds / 3600,
        (day_seconds % 3600) / 60,
        day_seconds % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::{cipher::consts::U16, Aes256};
    use aes_gcm::{
        aead::{generic_array::GenericArray, AeadInPlace, KeyInit},
        AesGcm,
    };
    use flate2::{write::ZlibEncoder, Compression};
    use hmac::{Hmac, Mac};
    use md5::Digest;
    use sha2::Sha256;
    use std::io::Read;
    use std::time::Duration;
    use tempfile::tempdir;
    type H = Hmac<Sha256>;

    fn encrypted(folder: &Path, sql: &str) -> (PathBuf, String) {
        let db_path = folder.join("source.db");
        let db = rusqlite::Connection::open(&db_path).expect("source db");
        db.execute_batch(&format!("PRAGMA synchronous=OFF; BEGIN;\n{sql}\nCOMMIT;"))
            .expect("invented SQL fixture");
        db.close().expect("close db");
        let mut bytes = Vec::new();
        File::open(&db_path)
            .expect("db file")
            .read_to_end(&mut bytes)
            .expect("read db");
        fs::remove_file(&db_path).expect("remove plaintext fixture");
        encrypted_bytes(folder, bytes)
    }
    fn encrypted_bytes(folder: &Path, bytes: Vec<u8>) -> (PathBuf, String) {
        let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
        z.write_all(&bytes).expect("compress");
        let compressed = z.finish().expect("finish");
        let key = (0..32).map(|b| format!("{b:02x}")).collect::<String>();
        let key_bytes: Vec<u8> = (0..32).collect();
        let mut mac = <H as Mac>::new_from_slice(&[0; 32]).expect("hmac");
        mac.update(&key_bytes);
        let first = mac.finalize().into_bytes();
        let mut mac = <H as Mac>::new_from_slice(&first).expect("hmac");
        mac.update(b"backup encryption\x01");
        let derived = mac.finalize().into_bytes();
        let iv = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        let cipher = AesGcm::<Aes256, U16>::new_from_slice(&derived).expect("cipher");
        let mut ciphertext = compressed;
        let tag = cipher
            .encrypt_in_place_detached(
                GenericArray::<u8, U16>::from_slice(&iv),
                b"",
                &mut ciphertext,
            )
            .expect("encrypt");
        let header = [
            0x1a, 0x12, 0x0a, 0x10, iv[0], iv[1], iv[2], iv[3], iv[4], iv[5], iv[6], iv[7], iv[8],
            iv[9], iv[10], iv[11], iv[12], iv[13], iv[14], iv[15],
        ];
        let mut encrypted = vec![header.len() as u8];
        encrypted.extend_from_slice(&header);
        encrypted.extend_from_slice(&ciphertext);
        encrypted.extend_from_slice(&tag);
        let digest = md5::Md5::digest(&encrypted);
        encrypted.extend_from_slice(&digest);
        let path = folder.join("invented.crypt15");
        fs::write(&path, encrypted).expect("encrypted fixture");
        (path, key)
    }
    fn encrypted_with_damaged_table_page(folder: &Path, sql: &str) -> (PathBuf, String) {
        let db_path = folder.join("source.db");
        let db = rusqlite::Connection::open(&db_path).expect("source db");
        db.execute_batch(&format!("PRAGMA synchronous=OFF; BEGIN;\n{sql}\nCOMMIT;"))
            .expect("invented SQL fixture");
        let root_page: u32 = db
            .query_row(
                "SELECT rootpage FROM sqlite_master WHERE type='table' AND name='message'",
                [],
                |row| row.get(0),
            )
            .expect("message table root page");
        db.close().expect("close db");
        let mut bytes = Vec::new();
        File::open(&db_path)
            .expect("db file")
            .read_to_end(&mut bytes)
            .expect("read db");
        fs::remove_file(&db_path).expect("remove plaintext fixture");
        let page_size = usize::from(u16::from_be_bytes([bytes[16], bytes[17]]));
        let table_page = usize::try_from(root_page - 1).expect("positive page number") * page_size;
        assert!(
            table_page >= page_size && bytes.len() > table_page + 64,
            "fixture has later table pages"
        );
        bytes[table_page] = 0xff;
        encrypted_bytes(folder, bytes)
    }
    fn fixture(folder: &Path, count: usize) -> (PathBuf, String) {
        let mut sql = String::from("CREATE TABLE jid(_id INTEGER,user TEXT,server TEXT,raw_string TEXT); CREATE TABLE chat(_id INTEGER,jid_row_id INTEGER,subject TEXT); CREATE TABLE message(_id INTEGER,chat_row_id INTEGER,from_me INTEGER,key_id INTEGER,sender_jid_row_id INTEGER,timestamp INTEGER,message_type INTEGER,text_data TEXT); CREATE TABLE message_media(message_row_id INTEGER,file_path TEXT,mime_type TEXT,media_caption TEXT,file_size INTEGER); INSERT INTO jid VALUES(1,'same','g.us','Same'),(2,'person','s.whatsapp.net','person@s.whatsapp.net'); INSERT INTO chat VALUES(1,1,'<chat \"title\">'),(2,1,'<chat \"title\">'),(3,2,'Person title');");
        for i in 0..count {
            sql.push_str(&format!(
                " INSERT INTO message VALUES({i},1,0,0,1,1700000000000,0,'m{i}');"
            ));
        }
        if count == 0 {
            sql.push_str(" INSERT INTO message VALUES(-1,1,0,0,NULL,1,0,'group sender fallback'),(-2,3,0,0,NULL,2,0,'person sender fallback');");
        }
        encrypted(folder, &sql)
    }
    fn schema() -> &'static str {
        "CREATE TABLE jid(_id INTEGER,user TEXT,server TEXT,raw_string TEXT); CREATE TABLE chat(_id INTEGER,jid_row_id INTEGER,subject TEXT); CREATE TABLE message(_id INTEGER,chat_row_id INTEGER,from_me INTEGER,key_id INTEGER,sender_jid_row_id INTEGER,timestamp INTEGER,message_type INTEGER,text_data TEXT); CREATE TABLE message_media(message_row_id INTEGER,file_path TEXT,mime_type TEXT,media_caption TEXT,file_size INTEGER); CREATE TABLE message_quoted(message_row_id INTEGER,text_data TEXT); INSERT INTO jid VALUES(1,'group','g.us','group@g.us'); INSERT INTO chat VALUES(1,1,'Invented chat');"
    }
    fn sql_with(rows: &str) -> String {
        format!("{}{rows}", schema())
    }
    fn run_export(folder: &Path, file: &Path, key_text: &str, stamp: &str) -> Exported {
        let key = Key::parse(key_text).expect("test key");
        export(
            folder,
            file,
            &key,
            stamp,
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("public export succeeds")
    }
    fn read_pages(result: &Exported) -> String {
        let mut content = String::new();
        for item in fs::read_dir(&result.folder).expect("export pages") {
            let item = item.expect("page entry");
            content.push_str(&fs::read_to_string(item.path()).expect("page text"));
        }
        content
    }
    fn decode_url_path(path: &str) -> String {
        let bytes = path.as_bytes();
        let mut decoded = Vec::new();
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] == b'%' {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).expect("URL hex");
                decoded.push(u8::from_str_radix(hex, 16).expect("URL byte"));
                index += 3;
            } else {
                decoded.push(bytes[index]);
                index += 1;
            }
        }
        String::from_utf8(decoded).expect("decoded URL path")
    }
    #[test]
    fn export_pages_messages_escapes_and_reports_fixed_utc_time() {
        let d = tempdir().expect("temp");
        let (file, key) = fixture(d.path(), 2001);
        let key = Key::parse(&key).expect("key");
        let mut progress_values = Vec::new();
        let result = export(
            d.path(),
            &file,
            &key,
            "test-stamp",
            Arc::new(AtomicBool::new(false)),
            |p| progress_values.push(p),
        )
        .expect("export");
        assert!(progress_values
            .iter()
            .all(|p| !format!("{p:?}").contains("m0")));
        assert_eq!(result.messages, 2001);
        let p1 = fs::read_to_string(result.folder.join("chat-1-1.html")).expect("page");
        assert!(p1.contains("chat-1-2.html"));
        assert!(p1.contains("index.html"));
        assert!(p1.contains("2023-11-14 22:13:20 UTC"));
        assert!(p1.contains("&lt;chat"));
        let p2 = fs::read_to_string(result.folder.join("chat-1-2.html")).expect("page2");
        assert!(p2.contains("Page 1"));
        let original_index = fs::read(result.folder.join("index.html")).expect("original index");
        let again = export(
            d.path(),
            &file,
            &key,
            "test-stamp",
            Arc::new(AtomicBool::new(false)),
            |_| {},
        );
        assert_eq!(
            again.expect_err("same stamp refuses").to_string(),
            "An export with this time already exists. Try again in a moment."
        );
        assert_eq!(
            fs::read(result.folder.join("index.html")).expect("preserved index"),
            original_index
        );
        let different = export(
            d.path(),
            &file,
            &key,
            "different-stamp",
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("different stamp");
        assert!(different.folder.is_dir());
        for invalid in ["", ".", "..", "a/b", "a\\b", "a:b", "x.", "x ", "bad\nname"] {
            let error = export(
                d.path(),
                &file,
                &key,
                invalid,
                Arc::new(AtomicBool::new(false)),
                |_| {},
            )
            .expect_err("invalid stamp");
            assert!(error.to_string().contains("not valid"));
        }
    }
    #[test]
    fn long_h_text_is_linear_and_javascript_is_not_linked() {
        let text = "h".repeat(1_000_000);
        let start = std::time::Instant::now();
        let out = render_text(&text);
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(!out.contains("<a "));
        let hostile = render_text("javascript:alert(1) https://safe.test/a).");
        assert!(!hostile.contains("javascript:</a>"));
        assert!(!render_text("file:///private/photo.jpg").contains("<a "));
        assert!(hostile.contains("https://safe.test/a</a>"));
        assert!(hostile.contains(")."));
    }
    #[test]
    fn base_notes_are_written_once_and_orphan_count_is_shown() {
        let d = tempdir().expect("temp");
        let db = rusqlite::Connection::open_in_memory().expect("db");
        db.execute_batch("CREATE TABLE jid(_id INTEGER,user TEXT,server TEXT,raw_string TEXT); CREATE TABLE chat(_id INTEGER,jid_row_id INTEGER,subject TEXT); CREATE TABLE message(_id INTEGER,chat_row_id INTEGER,from_me INTEGER,key_id INTEGER,sender_jid_row_id INTEGER,timestamp INTEGER,message_type INTEGER,text_data TEXT); CREATE TABLE message_media(message_row_id INTEGER,file_path TEXT,mime_type TEXT,media_caption TEXT,file_size INTEGER); INSERT INTO message VALUES(1,NULL,0,0,NULL,1,0,'orphan');")
            .expect("schema");
        fs::write(d.path().join("catalog.jsonl"), "").expect("catalog");
        let work = d.path().join("work");
        fs::create_dir(&work).expect("work");
        let note = "One base note.".to_string();
        let result = build(
            &db,
            &[],
            &ContactNames::empty(),
            &[note],
            1,
            &work,
            d.path(),
            d.path().join("uncatalogued.crypt15").as_path(),
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .expect("build");
        let index = fs::read_to_string(work.join("index.html")).expect("index");
        assert_eq!(index.matches("One base note.").count(), 1);
        assert!(index.contains("Messages without a chat</a> — 1 message</li>"));
        assert_eq!(result.4, 0);
    }

    #[test]
    fn real_export_uses_chat_title_only_for_one_person_sender_fallback() {
        let d = tempdir().expect("temp");
        let (file, key_text) = fixture(d.path(), 0);
        let key = Key::parse(&key_text).expect("key");
        let result = export(
            d.path(),
            &file,
            &key,
            "sender-test",
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("export");
        let group = fs::read_to_string(result.folder.join("chat-1-1.html")).expect("group page");
        let person = fs::read_to_string(result.folder.join("chat-3-1.html")).expect("person page");
        assert!(group.contains("Unknown sender"));
        assert_eq!(group.matches("&lt;chat").count(), 2);
        assert_eq!(person.matches("Person title").count(), 3);
    }

    #[test]
    fn failing_writer_error_has_export_sentence_and_keeps_io_cause() {
        struct FailWriter;
        impl Write for FailWriter {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::from(std::io::ErrorKind::WriteZero))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let io_error = FailWriter.write_all(b"invented").expect_err("writer fails");
        let error = map_export_error(anyhow::Error::new(io_error));
        assert_eq!(
            error.to_string(),
            "Could not write the export. Check folder access and free space, then try again."
        );
        assert!(error
            .chain()
            .any(|cause| cause.downcast_ref::<std::io::Error>().is_some()));
    }

    #[test]
    fn damaged_message_keeps_text_shows_notice_and_counts_once() {
        let message = Message {
            from_me: false,
            sender: Some("Sender�".into()),
            timestamp_value: None,
            message_type: MessageType::Text,
            text: Some("Visible text�".into()),
            text_damaged: true,
            media: Vec::new(),
            quoted: Some("Quoted�".into()),
        };
        let mut html = Vec::new();
        let mut linked = 0;
        let mut missing = 0;
        let mut unknown = 0;
        render_message(
            &mut html,
            &message,
            &HashMap::new(),
            Path::new("."),
            false,
            &mut linked,
            &mut missing,
            &mut unknown,
            None,
        )
        .expect("render");
        let html = String::from_utf8(html).expect("html");
        assert!(html.contains("Visible text�"));
        assert!(html.contains("Quoted�"));
        assert!(html.contains("Sender�"));
        assert_eq!(
            html.matches("Some of this message could not be read.")
                .count(),
            1
        );
        assert_eq!(unknown, 1);
    }
    #[test]
    fn public_export_shows_every_message_type_with_and_without_media() {
        let d = tempdir().expect("temp");
        let types = [
            (0, "plain text"),
            (1, "image text"),
            (2, "audio text"),
            (3, "video text"),
            (4, "contact text"),
            (5, "location text"),
            (7, "system text"),
            (9, "document text"),
            (13, "gif text"),
            (15, "deleted text"),
            (20, "sticker text"),
            (88, "unknown text"),
        ];
        let mut rows = String::new();
        for (index, (kind, text)) in types.iter().enumerate() {
            let base = index * 2 + 1;
            rows.push_str(&format!(" INSERT INTO message VALUES({base},1,0,0,NULL,{base}, {kind},'{text}'); INSERT INTO message VALUES({},1,0,0,NULL,{}, {kind},'{text} with row');", base + 1, base + 1));
            rows.push_str(&format!(" INSERT INTO message_media VALUES({},'Media/missing-{base}.dat','application/octet-stream','caption {base}',1);", base + 1));
        }
        let (file, key) = encrypted(d.path(), &sql_with(&rows));
        let result = run_export(d.path(), &file, &key, "types");
        let pages = read_pages(&result);
        for (_, text) in types {
            assert!(pages.contains(text), "missing {text}");
            assert!(pages.contains(&format!("{text} with row")));
        }
        for expected in [
            "Contact card",
            "Location",
            "System message",
            "Deleted message",
            "Message that Moota cannot show yet",
            "Not in this backup",
        ] {
            assert!(pages.contains(expected), "missing page text {expected}");
        }
        assert_eq!(
            (
                result.messages,
                result.media_linked,
                result.media_missing,
                result.messages_not_understood
            ),
            (24, 0, 18, 2)
        );
    }
    #[test]
    fn public_export_links_only_catalogued_exact_size_media_with_encoded_href() {
        let d = tempdir().expect("temp");
        let filename = "space # % ' é.jpg";
        let local = format!("nested/{filename}");
        let phone = "Media/WhatsApp Images/photo.jpg";
        let rows = format!(" INSERT INTO message VALUES(1,1,0,0,NULL,1,1,'picture'); INSERT INTO message_media VALUES(1,'{phone}','image/jpeg',NULL,6); INSERT INTO message VALUES(2,1,0,0,NULL,2,1,'absent'); INSERT INTO message_media VALUES(2,'Media/absent.jpg','image/jpeg',NULL,6); INSERT INTO message VALUES(3,1,0,0,NULL,3,1,'wrong size'); INSERT INTO message_media VALUES(3,'Media/wrong.jpg','image/jpeg',NULL,6); INSERT INTO message VALUES(4,1,0,0,NULL,4,1,'uncatalogued'); INSERT INTO message_media VALUES(4,'Media/uncatalogued.jpg','image/jpeg',NULL,6);");
        let (file, key) = encrypted(d.path(), &sql_with(&rows));
        let files = d.path().join("Files/nested");
        fs::create_dir_all(&files).expect("media folder");
        fs::write(files.join(filename), b"123456").expect("media file");
        fs::write(d.path().join("Files/other-size.jpg"), b"x").expect("wrong size file");
        let catalog = format!("{{\"phone\":\"/storage/emulated/0/WhatsApp/{phone}\",\"local\":\"{local}\",\"size\":6,\"modified\":0,\"sha256\":\"\"}}\n{{\"phone\":\"/storage/emulated/0/WhatsApp/Media/wrong.jpg\",\"local\":\"other-size.jpg\",\"size\":6,\"modified\":0,\"sha256\":\"\"}}\n");
        fs::write(d.path().join("catalog.jsonl"), catalog).expect("catalog");
        let result = run_export(d.path(), &file, &key, "media");
        let page_path = result.folder.join("chat-1-1.html");
        let page = fs::read_to_string(&page_path).expect("page");
        let href = "../../Files/nested/space%20%23%20%25%20%27%20%C3%A9.jpg";
        assert!(page.contains(&format!("src=\"{href}\"")));
        let target = page_path
            .parent()
            .expect("page folder")
            .join(decode_url_path(href));
        assert!(target.is_file(), "media href resolves from page folder");
        assert_eq!((result.media_linked, result.media_missing), (1, 3));
        assert_eq!(page.matches("Not in this backup").count(), 3);
    }
    #[test]
    fn public_export_handles_null_values_without_inventing_sender_or_time() {
        let d = tempdir().expect("temp");
        let rows = " INSERT INTO chat VALUES(2,NULL,NULL); INSERT INTO jid VALUES(2,NULL,NULL,NULL); INSERT INTO message VALUES(1,1,0,0,NULL,NULL,0,'null timestamp'); INSERT INTO message VALUES(2,1,0,NULL,NULL,1234,0,NULL); INSERT INTO message VALUES(3,2,0,0,2,NULL,0,'null title'); INSERT INTO message VALUES(4,1,NULL,0,NULL,NULL,NULL,'null direction'); INSERT INTO message VALUES(5,1,0,0,NULL,NULL,1,'null media'); INSERT INTO message_media VALUES(5,NULL,NULL,NULL,NULL); INSERT INTO message_quoted VALUES(5,NULL);";
        let (file, key) = encrypted(d.path(), &sql_with(rows));
        let result = run_export(d.path(), &file, &key, "nulls");
        let pages = read_pages(&result);
        assert!(pages.contains("null timestamp"));
        assert!(pages.contains("null title"));
        assert!(pages.contains("null direction"));
        assert!(pages.contains("null media"));
        assert_eq!(pages.matches("<time>").count(), 1);
        assert!(!pages.contains("<p dir=\"auto\">null</p>"));
        assert_eq!(pages.matches("Unknown sender").count(), 5);
        assert_eq!(result.messages, 5);
        assert_eq!(result.messages_not_understood, 1);
    }
    #[test]
    fn public_export_preserves_unsupported_schema_sentence() {
        let d = tempdir().expect("temp");
        let (file, key_text) = encrypted(d.path(), "CREATE TABLE message(_id INTEGER);");
        let key = Key::parse(&key_text).expect("key");
        let error = export(
            d.path(),
            &file,
            &key,
            "unsupported",
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("unsupported schema refused");
        assert_eq!(
            error.to_string(),
            "This version of WhatsApp is not supported yet."
        );
    }
    #[test]
    fn public_export_keeps_chat_when_title_fields_have_other_sqlite_types() {
        let d = tempdir().expect("temp");
        let rows = " INSERT INTO jid VALUES(1,12,X'626c6f62',CAST(X'ff' AS TEXT)); INSERT INTO jid VALUES(2,12,X'626c6f62',NULL); INSERT INTO chat VALUES(1,1,CAST(X'ff' AS TEXT)); INSERT INTO chat VALUES(2,1,X'626c6f62'); INSERT INTO chat VALUES(3,1,42); INSERT INTO chat VALUES(4,2,NULL);";
        let (file, key) = encrypted(d.path(), &sql_with(rows));
        let result = run_export(d.path(), &file, &key, "odd-titles");
        let index = fs::read_to_string(result.folder.join("index.html")).expect("index");
        assert!(index.contains("�"));
        assert!(index.contains("12@blob"));
        assert!(index.contains("42"));
        assert!(result.chats >= 4);
    }
    #[test]
    fn public_export_marks_nonpositive_and_missing_timestamps_unknown() {
        let d = tempdir().expect("temp");
        let rows = " INSERT INTO message VALUES(1,1,0,0,NULL,NULL,0,'null'); INSERT INTO message VALUES(2,1,0,0,NULL,0,0,'zero'); INSERT INTO message VALUES(3,1,0,0,NULL,-1,0,'negative'); INSERT INTO message VALUES(4,1,0,0,NULL,1,0,'positive');";
        let (file, key) = encrypted(d.path(), &sql_with(rows));
        let result = run_export(d.path(), &file, &key, "unknown-time");
        let page = fs::read_to_string(result.folder.join("chat-1-1.html")).expect("page");
        assert_eq!(page.matches("Time not known").count(), 3);
        assert_eq!(page.matches("<time>").count(), 1);
    }
    #[test]
    fn public_export_uses_media_mime_before_whatsapp_message_type() {
        let d = tempdir().expect("temp");
        let mut rows = String::new();
        let mut catalog = String::new();
        for (id, kind, mime) in [
            (1, 13, "image/gif"),
            (2, 1, "video/mp4"),
            (3, 13, "audio/mp4"),
            (4, 13, ""),
            (5, 0, "application/octet-stream"),
        ] {
            rows.push_str(&format!(" INSERT INTO message VALUES({id},1,0,0,NULL,{id},{kind},'media'); INSERT INTO message_media VALUES({id},'Media/{id}.dat','{mime}',NULL,1);"));
            catalog.push_str(&format!("{{\"phone\":\"/storage/emulated/0/WhatsApp/Media/{id}.dat\",\"local\":\"{id}.dat\",\"size\":1,\"modified\":0,\"sha256\":\"\"}}\n"));
        }
        let (file, key) = encrypted(d.path(), &sql_with(&rows));
        fs::create_dir_all(d.path().join("Files")).expect("files");
        for id in 1..=5 {
            fs::write(d.path().join(format!("Files/{id}.dat")), b"x").expect("media");
        }
        fs::write(d.path().join("catalog.jsonl"), catalog).expect("catalog");
        let result = run_export(d.path(), &file, &key, "media-kinds");
        let page = fs::read_to_string(result.folder.join("chat-1-1.html")).expect("page");
        assert!(page.contains("<img src=\"../../Files/1.dat\""));
        assert!(page.contains("<video controls src=\"../../Files/2.dat\""));
        assert!(page.contains("<audio controls src=\"../../Files/3.dat\""));
        assert!(page.contains("<video controls src=\"../../Files/4.dat\""));
        assert!(page.contains("<a href=\"../../Files/5.dat\">Open attachment</a>"));
    }
    #[test]
    fn public_export_escapes_hostile_database_text_in_every_context() {
        let d = tempdir().expect("temp");
        let rows = " INSERT INTO chat VALUES(2,NULL,'\"><script>alert(1)</script>'); INSERT INTO jid VALUES(2,''' onerror=','g.us',''' onerror='); INSERT INTO message VALUES(1,2,0,0,2,1,0,'\"><script>alert(1)</script> '' onerror='); INSERT INTO message_quoted VALUES(1,'\"><script>alert(1)</script> '' onerror='); INSERT INTO message_media VALUES(1,'Media/'' onerror=.jpg','image/jpeg','\"><script>alert(1)</script> '' onerror=',1);";
        let (file, key) = encrypted(d.path(), &sql_with(rows));
        fs::create_dir(d.path().join("Files")).expect("Files folder");
        fs::write(d.path().join("Files/' onerror=.jpg"), b"x").expect("hostile media name");
        fs::write(d.path().join("catalog.jsonl"), "{\"phone\":\"/storage/emulated/0/WhatsApp/Media/' onerror=.jpg\",\"local\":\"' onerror=.jpg\",\"size\":1,\"modified\":0,\"sha256\":\"\"}\n").expect("catalog");
        let result = run_export(d.path(), &file, &key, "hostile");
        for item in fs::read_dir(&result.folder).expect("pages") {
            let text = fs::read_to_string(item.expect("entry").path()).expect("html");
            assert!(!text.contains("<script"));
            assert!(!text.contains("href=\"'><"));
            assert!(!text.contains("src=\"'><"));
        }
        assert!(read_pages(&result).contains("%27%20onerror%3D.jpg"));
    }
    fn assert_private_outside_exports(folder: &Path, secrets: &[&str]) {
        fn walk(folder: &Path, root: &Path, secrets: &[&str]) {
            for item in fs::read_dir(folder).expect("walk folder") {
                let path = item.expect("walk entry").path();
                if path == root.join("Exports") || path.starts_with(root.join("Exports")) {
                    continue;
                }
                if path.is_dir() {
                    walk(&path, root, secrets);
                } else {
                    let bytes = fs::read(path).expect("read walked file");
                    for secret in secrets {
                        assert!(!bytes
                            .windows(secret.len())
                            .any(|window| window == secret.as_bytes()));
                    }
                }
            }
        }
        walk(folder, folder, secrets);
    }
    #[test]
    fn public_export_keeps_key_and_database_text_private_on_success_refusal_and_stop() {
        let secrets = [
            "never-export-this-body",
            "Private title marker",
            "Private sender marker",
        ];
        let mut rows = String::from(" INSERT INTO jid VALUES(2,'Private sender marker','s.whatsapp.net','Private sender marker'); INSERT INTO chat VALUES(2,2,'Private title marker');");
        rows.push_str(" INSERT INTO message VALUES(1,2,0,0,2,1,0,'never-export-this-body');");
        let success = tempdir().expect("success folder");
        let (file, key_text) = encrypted(success.path(), &sql_with(&rows));
        let key = Key::parse(&key_text).expect("key");
        let mut progress = Vec::new();
        let result = export(
            success.path(),
            &file,
            &key,
            "private-success",
            Arc::new(AtomicBool::new(false)),
            |value| progress.push(format!("{value:?}")),
        )
        .expect("success export");
        for secret in secrets.iter().chain([key_text.as_str()].iter()) {
            assert!(progress.iter().all(|value| !value.contains(secret)));
        }
        assert_private_outside_exports(
            success.path(),
            &[key_text.as_str(), secrets[0], secrets[1], secrets[2]],
        );
        let page = read_pages(&result);
        for secret in secrets {
            assert!(page.contains(secret));
        }

        let refused = tempdir().expect("refusal folder");
        let (file, key_text) = encrypted(refused.path(), &sql_with(&rows));
        let wrong = Key::parse(&"ff".repeat(32)).expect("wrong test key");
        let error = export(
            refused.path(),
            &file,
            &wrong,
            "private-wrong",
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("wrong key refusal");
        let error_text = format!("{error:#}");
        for secret in secrets.iter().chain([key_text.as_str()].iter()) {
            assert!(!error_text.contains(secret));
        }
        assert_private_outside_exports(
            refused.path(),
            &[key_text.as_str(), secrets[0], secrets[1], secrets[2]],
        );

        let stopped = tempdir().expect("stop folder");
        let (file, key_text) = encrypted(stopped.path(), &sql_with(&rows));
        let key = Key::parse(&key_text).expect("key");
        let flag = Arc::new(AtomicBool::new(false));
        let callback_flag = flag.clone();
        let mut stop_progress = Vec::new();
        let error = export(stopped.path(), &file, &key, "private-stop", flag, |value| {
            stop_progress.push(format!("{value:?}"));
            callback_flag.store(true, Ordering::SeqCst);
        })
        .expect_err("stop interrupts export");
        let error_text = format!("{error:#}");
        for secret in secrets.iter().chain([key_text.as_str()].iter()) {
            assert!(!error_text.contains(secret));
            assert!(stop_progress.iter().all(|value| !value.contains(secret)));
        }
        assert_private_outside_exports(
            stopped.path(),
            &[key_text.as_str(), secrets[0], secrets[1], secrets[2]],
        );
    }
    #[test]
    fn exact_media_match_refuses_hostile_and_symlink_paths() {
        let d = tempdir().expect("temp");
        let root = d.path().join("Files");
        fs::create_dir_all(root.join("nested/Files")).expect("folders");
        fs::write(root.join("nested/Files/pic.jpg"), b"x").expect("media");
        let phone = "/storage/emulated/0/WhatsApp/Media/WhatsApp Images/IMG-1.jpg".to_string();
        let mut map = HashMap::new();
        map.insert(
            phone.clone(),
            backup::Entry {
                phone,
                local: "nested/Files/pic.jpg".into(),
                size: 1,
                modified: 0,
                sha256: String::new(),
            },
        );
        assert_eq!(
            resolve_media("Media/WhatsApp Images/IMG-1.jpg", &map, d.path(), false).as_deref(),
            Some("nested/Files/pic.jpg")
        );
        for hostile in [
            "../IMG-1.jpg",
            "Media//IMG-1.jpg",
            "Media\\IMG-1.jpg",
            "/tmp/IMG-1.jpg",
        ] {
            assert!(resolve_media(hostile, &map, d.path(), false).is_none());
        }
        let similar = "/storage/emulated/0/WhatsApp/Other/IMG-1.jpg".to_string();
        let mut wrong = HashMap::new();
        wrong.insert(
            similar.clone(),
            backup::Entry {
                phone: similar,
                local: "nested/Files/pic.jpg".into(),
                size: 1,
                modified: 0,
                sha256: String::new(),
            },
        );
        assert!(
            resolve_media("Media/WhatsApp Images/IMG-1.jpg", &wrong, d.path(), false).is_none()
        );
    }
    #[test]
    fn public_export_resolves_media_for_the_encrypted_file_app_only() {
        for business in [false, true] {
            let d = tempdir().expect("temp");
            let rows = " INSERT INTO message VALUES(1,1,0,0,NULL,1,3,'video'); INSERT INTO message_media VALUES(1,'Media/shared.mp4','video/mp4',NULL,4);";
            let (source, key_text) = encrypted(d.path(), &sql_with(rows));
            fs::create_dir_all(d.path().join("Files")).expect("files");
            let encrypted_file = d.path().join("Files/database.crypt15");
            fs::copy(source, &encrypted_file).expect("copy invented encrypted file");
            fs::write(d.path().join("Files/personal.mp4"), b"pers").expect("personal media");
            fs::write(d.path().join("Files/business.mp4"), b"busi").expect("business media");
            let app_root = if business {
                "/storage/emulated/0/Android/media/com.whatsapp.w4b/WhatsApp Business"
            } else {
                "/storage/emulated/0/Android/media/com.whatsapp/WhatsApp"
            };
            let other_root = if business {
                "/storage/emulated/0/Android/media/com.whatsapp/WhatsApp"
            } else {
                "/storage/emulated/0/Android/media/com.whatsapp.w4b/WhatsApp Business"
            };
            let app_local = if business {
                "business.mp4"
            } else {
                "personal.mp4"
            };
            let other_local = if business {
                "personal.mp4"
            } else {
                "business.mp4"
            };
            let encrypted_phone = if business {
                "/storage/emulated/0/WhatsApp Business/Databases/msgstore.db.crypt15"
            } else {
                "/storage/emulated/0/WhatsApp/Databases/msgstore.db.crypt15"
            };
            let catalog = format!(
                "{{\"phone\":\"{app_root}/Media/shared.mp4\",\"local\":\"{app_local}\",\"size\":4,\"modified\":0,\"sha256\":\"\"}}\n{{\"phone\":\"{other_root}/Media/shared.mp4\",\"local\":\"{other_local}\",\"size\":4,\"modified\":0,\"sha256\":\"\"}}\n{{\"phone\":\"{encrypted_phone}\",\"local\":\"database.crypt15\",\"size\":1,\"modified\":0,\"sha256\":\"\"}}\n"
            );
            fs::write(d.path().join("catalog.jsonl"), catalog).expect("catalog");
            let result = run_export(d.path(), &encrypted_file, &key_text, "app-media");
            let page = fs::read_to_string(result.folder.join("chat-1-1.html")).expect("page");
            assert!(page.contains(&format!("../../Files/{app_local}")));
            assert!(!page.contains(&format!("../../Files/{other_local}")));
        }
    }
    #[test]
    fn public_export_uses_title_precedence_and_chat_fallback() {
        let d = tempdir().expect("temp");
        let rows = [
            "INSERT INTO jid VALUES(10,'u10','g.us',CAST(X'ff' AS TEXT));",
            "INSERT INTO jid VALUES(11,'u11','s.whatsapp.net','');",
            "INSERT INTO jid VALUES(12,12,X'626c6f62',NULL);",
            "INSERT INTO jid VALUES(13,'onlyuser',NULL,NULL);",
            "INSERT INTO chat VALUES(10,10,'');",
            "INSERT INTO chat VALUES(11,11,NULL);",
            "INSERT INTO chat VALUES(12,12,NULL);",
            "INSERT INTO chat VALUES(13,13,NULL);",
            "INSERT INTO chat VALUES(14,10,X'626c6f62');",
            "INSERT INTO chat VALUES(15,10,42);",
            "INSERT INTO chat VALUES(16,10,'Chosen subject');",
        ]
        .join(" ");
        let (file, key) = encrypted(d.path(), &sql_with(&format!(" {rows}")));
        let result = run_export(d.path(), &file, &key, "title-order");
        let index = fs::read_to_string(result.folder.join("index.html")).expect("index");
        assert_eq!(result.chats, 8);
        for expected in [
            ">\u{FFFD}</a>",
            ">u11@s.whatsapp.net</a>",
            ">12@blob</a>",
            ">Chat</a>",
            ">blob</a>",
            ">42</a>",
            ">Chosen subject</a>",
        ] {
            assert!(index.contains(expected), "missing title {expected}");
        }
    }
    #[test]
    fn public_export_resolves_media_mime_case_and_all_fallback_types() {
        let d = tempdir().expect("temp");
        let mut rows = String::new();
        let mut catalog = String::new();
        let cases = [
            (1, 13, Some("VIDEO/MP4")),
            (2, 13, Some("IMAGE/GIF")),
            (3, 1, None),
            (4, 20, None),
            (5, 3, None),
            (6, 2, None),
            (7, 9, None),
            (8, 13, None),
        ];
        fs::create_dir_all(d.path().join("Files")).expect("files");
        for (id, kind, mime) in cases {
            let mime_sql = mime.map_or_else(|| "NULL".to_string(), |m| format!("'{m}'"));
            rows.push_str(&format!(
                " INSERT INTO message VALUES({id},1,0,0,NULL,{id},{kind},'m'); \
                  INSERT INTO message_media VALUES({id},'Media/{id}.dat',{mime_sql},NULL,1);"
            ));
            catalog.push_str(&format!(
                "{{\"phone\":\"/storage/emulated/0/WhatsApp/Media/{id}.dat\",\
                  \"local\":\"{id}.dat\",\"size\":1,\"modified\":0,\"sha256\":\"\"}}\n"
            ));
            fs::write(d.path().join(format!("Files/{id}.dat")), b"x").expect("media");
        }
        let (file, key) = encrypted(d.path(), &sql_with(&rows));
        fs::write(d.path().join("catalog.jsonl"), catalog).expect("catalog");
        let result = run_export(d.path(), &file, &key, "media-fallbacks");
        let page = fs::read_to_string(result.folder.join("chat-1-1.html")).expect("page");
        for expected in [
            "<video controls src=\"../../Files/1.dat\"",
            "<img src=\"../../Files/2.dat\"",
            "<img src=\"../../Files/3.dat\"",
            "<img src=\"../../Files/4.dat\"",
            "<video controls src=\"../../Files/5.dat\"",
            "<audio controls src=\"../../Files/6.dat\"",
            "<a href=\"../../Files/7.dat\">Open attachment</a>",
            "<video controls src=\"../../Files/8.dat\"",
        ] {
            assert!(page.contains(expected), "missing {expected}");
        }
    }
    #[test]
    fn public_export_handles_uncatalogued_shared_and_legacy_business_media() {
        let rows = concat!(
            " INSERT INTO message VALUES(1,1,0,0,NULL,1,3,'video');",
            " INSERT INTO message_media VALUES(1,'Media/shared.mp4','video/mp4',NULL,4);"
        );
        let setup = |dir: &Path, catalog: String| {
            let (source, key_text) = encrypted(dir, &sql_with(rows));
            fs::create_dir_all(dir.join("Files")).expect("files");
            let encrypted_file = dir.join("Files/database.crypt15");
            fs::copy(source, &encrypted_file).expect("copy invented encrypted file");
            fs::write(dir.join("Files/personal.mp4"), b"pers").expect("personal media");
            fs::write(dir.join("Files/business.mp4"), b"busi").expect("business media");
            fs::write(dir.join("catalog.jsonl"), catalog).expect("catalog");
            (encrypted_file, key_text)
        };
        let personal_modern = "/storage/emulated/0/Android/media/com.whatsapp/WhatsApp";
        let business_modern =
            "/storage/emulated/0/Android/media/com.whatsapp.w4b/WhatsApp Business";
        let personal_legacy = "/storage/emulated/0/WhatsApp";
        let business_legacy = "/storage/emulated/0/WhatsApp Business";
        let pair_lines = |p_root: &str, b_root: &str| {
            format!(
                "{{\"phone\":\"{p_root}/Media/shared.mp4\",\"local\":\"personal.mp4\",\"size\":4,\"modified\":0,\"sha256\":\"\"}}\n\
                 {{\"phone\":\"{b_root}/Media/shared.mp4\",\"local\":\"business.mp4\",\"size\":4,\"modified\":0,\"sha256\":\"\"}}\n"
            )
        };

        let uncatalogued = tempdir().expect("uncatalogued");
        let (file, key) = setup(
            uncatalogued.path(),
            pair_lines(personal_modern, business_modern),
        );
        let result = run_export(uncatalogued.path(), &file, &key, "uncatalogued");
        let page = fs::read_to_string(result.folder.join("chat-1-1.html")).expect("page");
        assert!(page.contains("../../Files/personal.mp4"));
        assert!(!page.contains("../../Files/business.mp4"));

        let shared = tempdir().expect("shared");
        let shared_catalog = format!(
            "{}{{\"phone\":\"{personal_legacy}/Databases/msgstore.db.crypt15\",\"local\":\"database.crypt15\",\"size\":1,\"modified\":0,\"sha256\":\"\"}}\n\
             {{\"phone\":\"{business_legacy}/Databases/msgstore.db.crypt15\",\"local\":\"database.crypt15\",\"size\":1,\"modified\":0,\"sha256\":\"\"}}\n",
            pair_lines(personal_modern, business_modern)
        );
        let (file, key) = setup(shared.path(), shared_catalog);
        let result = run_export(shared.path(), &file, &key, "shared");
        let page = fs::read_to_string(result.folder.join("chat-1-1.html")).expect("page");
        assert!(page.contains("../../Files/personal.mp4"));
        assert!(!page.contains("../../Files/business.mp4"));

        let legacy_business = tempdir().expect("legacy business");
        let legacy_catalog = format!(
            "{}{{\"phone\":\"{business_legacy}/Databases/msgstore.db.crypt15\",\"local\":\"database.crypt15\",\"size\":1,\"modified\":0,\"sha256\":\"\"}}\n",
            pair_lines(personal_legacy, business_legacy)
        );
        let (file, key) = setup(legacy_business.path(), legacy_catalog);
        let result = run_export(legacy_business.path(), &file, &key, "legacy-business");
        let page = fs::read_to_string(result.folder.join("chat-1-1.html")).expect("page");
        assert!(page.contains("../../Files/business.mp4"));
        assert!(!page.contains("../../Files/personal.mp4"));
    }
    #[test]
    fn wrong_key_held_lock_and_stop_leave_no_export() {
        let d = tempdir().expect("temp");
        let (file, key_text) = fixture(d.path(), 4);
        let key = Key::parse(&key_text).expect("key");
        let wrong = Key::parse(&"ff".repeat(32)).expect("wrong key");
        let err = export(
            d.path(),
            &file,
            &wrong,
            "wrong-stamp",
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("wrong key");
        let error_text = format!("{err:#}");
        assert!(!error_text.contains("m0"));
        assert!(!error_text.contains(&key_text));
        assert!(!error_text.contains("<chat"));
        assert!(!d.path().join("Exports").exists());
        let _lock = FolderLock::take(d.path()).expect("held lock");
        assert!(export(
            d.path(),
            &file,
            &key,
            "test-stamp",
            Arc::new(AtomicBool::new(false)),
            |_| {}
        )
        .is_err());
        drop(_lock);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_cb = stop.clone();
        let result = export(d.path(), &file, &key, "stop-stamp", stop, move |p| {
            if p.messages_done > 0 {
                stop_cb.store(true, Ordering::SeqCst);
            }
        });
        assert!(result.is_err());
        let unfinished = d.path().join("Unfinished");
        assert!(fs::read_dir(unfinished)
            .expect("unfinished")
            .next()
            .is_none());
    }
    fn assert_unfinished_empty(folder: &Path) {
        let unfinished = folder.join("Unfinished");
        assert!(fs::read_dir(unfinished)
            .expect("unfinished folder")
            .next()
            .is_none());
    }
    fn message_rows(chat_id: Option<i64>, count: usize, prefix: &str) -> String {
        (0..count)
            .map(|i| {
                format!(
                    " INSERT INTO message VALUES({i}, {},0,0,NULL,{i},0,'{prefix}{i:05}');",
                    chat_id.map_or_else(|| "NULL".to_string(), |id| id.to_string())
                )
            })
            .collect()
    }
    fn assert_page_set(result: &Exported, base: &str, count: usize, expected_pages: usize) {
        let mut counts = vec![0usize; count];
        let mut total_seen = 0usize;
        for page_number in 1..=expected_pages {
            let page = fs::read_to_string(result.folder.join(format!("{base}-{page_number}.html")))
                .expect("expected page exists");
            let mut rest = page.as_str();
            while let Some(pos) = rest.find("item-") {
                let after = &rest[pos + 5..];
                if let Some(number) = after
                    .get(..5)
                    .filter(|digits| digits.bytes().all(|b| b.is_ascii_digit()))
                    .and_then(|digits| digits.parse::<usize>().ok())
                    .filter(|&number| number < count)
                {
                    counts[number] += 1;
                    total_seen += 1;
                }
                rest = after;
            }
            if expected_pages > 1 {
                for linked_page in 1..=expected_pages {
                    assert!(page.contains(&format!("href=\"{base}-{linked_page}.html\"")));
                    assert!(result
                        .folder
                        .join(format!("{base}-{linked_page}.html"))
                        .is_file());
                }
            }
        }
        assert_eq!(total_seen, count);
        for (number, seen_count) in counts.iter().enumerate() {
            assert_eq!(*seen_count, 1, "item-{number:05} should appear once");
        }
    }
    #[test]
    fn public_export_refuses_a_damaged_later_database_page_and_cleans_work() {
        let d = tempdir().expect("temp");
        let rows = message_rows(Some(1), 900, "damaged-");
        let (file, key_text) = encrypted_with_damaged_table_page(d.path(), &sql_with(&rows));
        let key = Key::parse(&key_text).expect("key");
        let error = export(
            d.path(),
            &file,
            &key,
            "damaged-page",
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("damaged page refused");
        assert_eq!(
            error.to_string(),
            "Could not read the WhatsApp database. Check the backup and try again."
        );
        assert!(!d.path().join("Exports/WhatsApp damaged-page").exists());
        assert_unfinished_empty(d.path());
    }
    #[test]
    fn public_export_rejects_truncated_and_changed_inputs_without_modifying_them() {
        let success = tempdir().expect("success temp");
        let (success_file, success_key) = encrypted(
            success.path(),
            &sql_with(" INSERT INTO message VALUES(1,1,0,0,NULL,1,0,'invented');"),
        );
        let success_before = fs::read(&success_file).expect("successful input before export");
        run_export(success.path(), &success_file, &success_key, "success");
        assert_eq!(
            fs::read(&success_file).expect("successful input after export"),
            success_before
        );

        let d = tempdir().expect("temp");
        let (fixture_file, key_text) = encrypted(
            d.path(),
            &sql_with(" INSERT INTO message VALUES(1,1,0,0,NULL,1,0,'invented');"),
        );
        let original = fs::read(&fixture_file).expect("encrypted source");
        let key = Key::parse(&key_text).expect("key");
        let mut cases = Vec::new();
        cases.push(original[..original.len() - 1].to_vec());
        let mut changed = original.clone();
        let changed_index = changed.len() / 2;
        changed[changed_index] ^= 1;
        cases.push(changed);
        for (index, bytes) in cases.iter().enumerate() {
            fs::write(&fixture_file, bytes).expect("replace invented encrypted fixture");
            let before = fs::read(&fixture_file).expect("input before export");
            let error = export(
                d.path(),
                &fixture_file,
                &key,
                &format!("refusal-{index}"),
                Arc::new(AtomicBool::new(false)),
                |_| {},
            )
            .expect_err("damaged encrypted file refused");
            assert!(error.to_string().contains("WhatsApp backup"));
            assert_eq!(fs::read(&fixture_file).expect("input after export"), before);
            assert!(!d.path().join("Exports").exists());
            assert_unfinished_empty(d.path());
        }
    }
    #[test]
    fn public_export_splits_chat_and_orphan_messages_at_exact_page_boundaries() {
        for (count, page_count) in [(2000, 1), (2001, 2), (4000, 2)] {
            for chat_id in [Some(1), None] {
                let d = tempdir().expect("temp");
                let rows = message_rows(chat_id, count, "item-");
                let (file, key) = encrypted(d.path(), &sql_with(&rows));
                let result = run_export(d.path(), &file, &key, "pages");
                let base = if chat_id.is_some() {
                    "chat-1"
                } else {
                    "chat-orphans"
                };
                assert_eq!(result.messages, count as u64);
                assert_page_set(&result, base, count, page_count);
                let pages = fs::read_dir(&result.folder)
                    .expect("export folder")
                    .filter_map(Result::ok)
                    .filter(|entry| entry.file_name().to_string_lossy().starts_with(base))
                    .count();
                assert_eq!(pages, page_count);
            }
        }
    }
    #[test]
    fn public_export_stops_later_chat_and_orphan_streams_then_retries() {
        let d = tempdir().expect("chat folder");
        let mut rows = message_rows(Some(1), 2, "first-");
        rows.push_str(" INSERT INTO chat VALUES(2,1,'Second');");
        rows.push_str(&message_rows(Some(2), 1000, "second-"));
        let (file, key_text) = encrypted(d.path(), &sql_with(&rows));
        let key = Key::parse(&key_text).expect("key");
        let stop = Arc::new(AtomicBool::new(false));
        let callback_stop = stop.clone();
        let error = export(d.path(), &file, &key, "stopped-chat", stop, move |p| {
            if p.chats_done == 1 && p.messages_done >= 500 {
                callback_stop.store(true, Ordering::SeqCst);
            }
        })
        .expect_err("second chat interrupted");
        assert!(matches!(
            error.downcast_ref::<crate::adb::Error>(),
            Some(crate::adb::Error::Stopped)
        ));
        assert!(!d.path().join("Exports/WhatsApp stopped-chat").exists());
        assert_unfinished_empty(d.path());
        let retry = run_export(d.path(), &file, &key_text, "retry-chat");
        assert_eq!(retry.messages, 1002);

        let d = tempdir().expect("orphan folder");
        let rows = message_rows(None, 1000, "orphan-");
        let (file, key_text) = encrypted(d.path(), &sql_with(&rows));
        let key = Key::parse(&key_text).expect("key");
        let stop = Arc::new(AtomicBool::new(false));
        let callback_stop = stop.clone();
        let error = export(d.path(), &file, &key, "stopped-orphans", stop, move |p| {
            if p.messages_done >= 500 {
                callback_stop.store(true, Ordering::SeqCst);
            }
        })
        .expect_err("orphan stream interrupted");
        assert!(matches!(
            error.downcast_ref::<crate::adb::Error>(),
            Some(crate::adb::Error::Stopped)
        ));
        assert!(!d.path().join("Exports/WhatsApp stopped-orphans").exists());
        assert_unfinished_empty(d.path());
        let retry = run_export(d.path(), &file, &key_text, "retry-orphans");
        assert_eq!(retry.messages, 1000);
    }
    #[test]
    fn public_export_cleans_only_exact_crash_leftovers() {
        let d = tempdir().expect("temp");
        let unfinished = d.path().join("Unfinished");
        fs::create_dir_all(&unfinished).expect("unfinished");
        fs::write(unfinished.join("whatsapp-7.db"), b"old").expect("old db");
        fs::write(unfinished.join("whatsapp-7.db-wal"), b"old").expect("old wal");
        fs::create_dir(unfinished.join("whatsapp-export-3")).expect("old export");
        fs::write(unfinished.join("whatsapp-notes.db"), b"keep").expect("notes");
        fs::write(unfinished.join("whatsapp-export-3x"), b"keep").expect("similar file");
        #[cfg(unix)]
        {
            let target = d.path().join("symlink-target");
            fs::write(&target, b"keep").expect("symlink target");
            std::os::unix::fs::symlink(target, unfinished.join("whatsapp-9.db")).expect("symlink");
        }
        let (file, key) = fixture(d.path(), 1);
        let result = run_export(d.path(), &file, &key, "cleanup");
        assert!(result.folder.is_dir());
        assert!(!unfinished.join("whatsapp-7.db").exists());
        assert!(!unfinished.join("whatsapp-7.db-wal").exists());
        assert!(!unfinished.join("whatsapp-export-3").exists());
        assert_eq!(
            fs::read(unfinished.join("whatsapp-notes.db")).expect("notes"),
            b"keep"
        );
        assert_eq!(
            fs::read(unfinished.join("whatsapp-export-3x")).expect("similar file"),
            b"keep"
        );
        #[cfg(unix)]
        assert!(fs::symlink_metadata(unfinished.join("whatsapp-9.db")).is_ok());
    }
    #[test]
    fn public_export_leaves_older_exports_untouched() {
        let d = tempdir().expect("temp");
        let old = d.path().join("Exports/WhatsApp old");
        fs::create_dir_all(&old).expect("old export");
        fs::write(old.join("index.html"), b"older export fixture").expect("old index");
        let (file, key) = fixture(d.path(), 1);
        let result = run_export(d.path(), &file, &key, "new");
        assert!(result.folder.is_dir());
        assert_eq!(
            fs::read(old.join("index.html")).expect("old index"),
            b"older export fixture"
        );
    }
    #[test]
    fn validate_stamp_refuses_windows_forbidden_characters() {
        for ch in ['<', '>', '"', '|', '?', '*'] {
            let stamp = format!("2026-12-29{ch}12-00");
            let error = validate_stamp(&stamp).expect_err("forbidden stamp character refused");
            assert_eq!(
                error.to_string(),
                "The export time is not valid. Choose another time and try again."
            );
        }
        assert!(validate_stamp("2026-12-29 12-00-00").is_ok());
    }

    #[test]
    fn public_export_notes_increment_files_case_insensitively_and_omits_when_absent() {
        let without = tempdir().expect("temp without increments");
        let (file, key) = fixture(without.path(), 1);
        fs::write(without.path().join("msgstore-2026-12-01.1.db.crypt15"), b"")
            .expect("other backup file");
        let exported = run_export(without.path(), &file, &key, "no-inc");
        assert!(!exported.notes.iter().any(|note| note == INCREMENT_NOTE));
        let index = fs::read_to_string(exported.folder.join("index.html")).expect("index");
        assert!(!index.contains(INCREMENT_NOTE));

        let with = tempdir().expect("temp with increments");
        let (file, key) = fixture(with.path(), 1);
        fs::write(with.path().join("MsgStore-Increment-1.db.crypt15"), b"")
            .expect("increment file");
        fs::write(with.path().join("MSGSTORE-INCREMENT-2.db.crypt14"), b"")
            .expect("second increment file");
        let exported = run_export(with.path(), &file, &key, "with-inc");
        assert_eq!(
            exported
                .notes
                .iter()
                .filter(|note| note.as_str() == INCREMENT_NOTE)
                .count(),
            1
        );
        let index = fs::read_to_string(exported.folder.join("index.html")).expect("index");
        assert_eq!(index.matches(INCREMENT_NOTE).count(), 1);
    }

    #[test]
    fn has_increment_files_errors_when_folder_cannot_be_listed() {
        let d = tempdir().expect("temp");
        let missing = d.path().join("missing/msgstore.db.crypt15");
        let error = has_increment_files(&missing).expect_err("missing folder fails");
        assert_eq!(error.to_string(), BACKUP_FOLDER_LIST_ERROR);
        assert!(!error.to_string().contains("missing"));
    }

    #[cfg(unix)]
    #[test]
    fn public_export_fails_when_encrypted_folder_cannot_be_listed() {
        use std::os::unix::fs::PermissionsExt;
        struct RestoreMode(PathBuf);
        impl Drop for RestoreMode {
            fn drop(&mut self) {
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
            }
        }
        let backup_dir = tempdir().expect("backup dir");
        let source_dir = tempdir().expect("source dir");
        let (file, key_text) = fixture(source_dir.path(), 1);
        fs::set_permissions(source_dir.path(), fs::Permissions::from_mode(0o111))
            .expect("remove read permission on source folder");
        let _restore = RestoreMode(source_dir.path().to_path_buf());
        let key = Key::parse(&key_text).expect("key");
        let error = export(
            backup_dir.path(),
            &file,
            &key,
            "unlistable",
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("unlistable backup folder fails export");
        assert_eq!(error.to_string(), BACKUP_FOLDER_LIST_ERROR);
        assert!(!backup_dir.path().join("Exports").exists());
        assert_unfinished_empty(backup_dir.path());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_export_roots_are_refused_before_touching_targets() {
        for root_name in ["Exports", "Unfinished"] {
            let d = tempdir().expect("temp");
            let (file, key_text) = fixture(d.path(), 1);
            let key = Key::parse(&key_text).expect("key");
            let target = d.path().join("target");
            fs::create_dir(&target).expect("target");
            std::os::unix::fs::symlink(&target, d.path().join(root_name)).expect("link");
            let error = export(
                d.path(),
                &file,
                &key,
                "safe-stamp",
                Arc::new(AtomicBool::new(false)),
                |_| {},
            )
            .expect_err("symlink root refuses");
            assert!(error.to_string().contains("Could not"));
            assert!(fs::read_dir(target)
                .expect("target contents")
                .next()
                .is_none());
        }
    }

    #[test]
    fn every_special_character_is_escaped() {
        assert_eq!(
            escape("&lt; <b> \"x\" 'y'"),
            "&amp;lt; &lt;b&gt; &quot;x&quot; &#39;y&#39;"
        );
        assert_eq!(
            render_text("https://example.test/?a=1&b=\"onload='x'"),
            "<a rel=\"noopener noreferrer\" href=\"https://example.test/?a=1&amp;b=&quot;onload=&#39;x&#39;\">https://example.test/?a=1&amp;b=&quot;onload=&#39;x&#39;</a>"
        );
    }

    #[cfg(unix)]
    #[test]
    fn media_behind_a_link_is_not_linked_even_when_the_size_matches() {
        let d = tempdir().expect("temp");
        let root = d.path().join("Files");
        fs::create_dir(&root).expect("folder");
        fs::write(d.path().join("outside.jpg"), b"x").expect("outside file");
        std::os::unix::fs::symlink(d.path().join("outside.jpg"), root.join("pic.jpg"))
            .expect("link");
        let phone = "/storage/emulated/0/WhatsApp/Media/pic.jpg".to_string();
        let map = HashMap::from([(
            phone.clone(),
            backup::Entry {
                phone,
                local: "pic.jpg".into(),
                size: 1,
                modified: 0,
                sha256: String::new(),
            },
        )]);
        assert!(resolve_media("Media/pic.jpg", &map, d.path(), false).is_none());
    }

    #[test]
    fn a_failure_while_writing_pages_leaves_no_half_export() {
        let d = tempdir().expect("temp");
        let (file, key_text) = fixture(d.path(), 1);
        fs::create_dir(d.path().join("catalog.jsonl")).expect("unreadable catalog");
        export(
            d.path(),
            &file,
            &Key::parse(&key_text).expect("key"),
            "late-failure",
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("catalog cannot be read");
        assert!(!d.path().join("Exports/WhatsApp late-failure").exists());
        assert_unfinished_empty(d.path());
    }

    fn write_contacts(folder: &Path, contacts: &[crate::personal::contacts::Contact]) -> PathBuf {
        let personal = folder.join("Personal");
        fs::create_dir_all(&personal).expect("personal dir");
        let path = personal.join("contacts.jsonl");
        let mut content = String::new();
        for contact in contacts {
            content.push_str(&serde_json::to_string(contact).expect("contact json"));
            content.push('\n');
        }
        fs::write(&path, content.as_bytes()).expect("write contacts");
        path
    }

    fn contact(
        id: i64,
        name: Option<&str>,
        numbers: &[&str],
    ) -> crate::personal::contacts::Contact {
        use crate::personal::contacts::{Contact, Detail, PhoneKind};
        Contact {
            id,
            display_name: name.map(str::to_string),
            starred: false,
            photo: None,
            details: numbers
                .iter()
                .map(|number| Detail::Phone {
                    number: (*number).to_string(),
                    phone_kind: PhoneKind::Mobile,
                    label: None,
                    primary: false,
                })
                .collect(),
        }
    }

    #[test]
    fn public_export_shows_contact_names_strictly_and_escapes_everywhere() {
        let d = tempdir().expect("temp");
        let sql = sql_with(concat!(
            " INSERT INTO jid VALUES(2,'910001112222','s.whatsapp.net','910001112222@s.whatsapp.net');",
            " INSERT INTO jid VALUES(3,'910003334444','s.whatsapp.net','910003334444@s.whatsapp.net');",
            " INSERT INTO jid VALUES(4,'440001112222','s.whatsapp.net','440001112222@s.whatsapp.net');",
            " INSERT INTO jid VALUES(5,'910005556666','s.whatsapp.net','910005556666@s.whatsapp.net');",
            " INSERT INTO jid VALUES(6,'910007778888','s.whatsapp.net','910007778888@s.whatsapp.net');",
            " INSERT INTO jid VALUES(7,'910001112222','g.us','910001112222@g.us');",
            " INSERT INTO jid VALUES(8,NULL,NULL,'910009990000@s.whatsapp.net');",
            " INSERT INTO chat VALUES(2,2,NULL);",
            " INSERT INTO chat VALUES(3,3,NULL);",
            " INSERT INTO chat VALUES(4,4,NULL);",
            " INSERT INTO chat VALUES(5,5,NULL);",
            " INSERT INTO chat VALUES(6,6,NULL);",
            " INSERT INTO chat VALUES(7,7,NULL);",
            " INSERT INTO chat VALUES(8,8,NULL);",
            " INSERT INTO message VALUES(1,1,0,0,2,1,0,'group msg');",
            " INSERT INTO message VALUES(2,1,0,0,7,2,0,'group jid msg');",
            " INSERT INTO message VALUES(3,2,0,0,NULL,3,0,'direct fallback');",
            " INSERT INTO message VALUES(4,8,0,0,8,4,0,'raw jid msg');",
        ));
        let (file, key) = encrypted(d.path(), &sql);
        let contacts_path = write_contacts(
            d.path(),
            &[
                contact(1, Some("<b>\"x\"&'y'</b>"), &["+91 000 111 2222"]),
                contact(2, Some("Twice"), &["+91 000 333 4444", "+91-000-333-4444"]),
                contact(3, Some("Local Only"), &["910005556666"]),
                contact(4, Some("Shared"), &["+910007778888"]),
                contact(5, Some("Shared"), &["+91 000 777 8888"]),
                contact(6, Some("Raw Match"), &["+910009990000"]),
            ],
        );
        let before = fs::read(&contacts_path).expect("contacts before");
        let result = run_export(d.path(), &file, &key, "contacts");
        assert_eq!(fs::read(&contacts_path).expect("contacts after"), before);
        assert!(!result
            .notes
            .iter()
            .any(|note| note == names::CONTACTS_UNREADABLE_NOTE));

        let escaped = "&lt;b&gt;&quot;x&quot;&amp;&#39;y&#39;&lt;/b&gt; (+910001112222)";
        let index = fs::read_to_string(result.folder.join("index.html")).expect("index");
        assert!(index.contains("href=\"chat-2-1.html\""));
        assert!(index.contains(escaped));
        assert!(!index.contains("<b>\"x\"&'y'</b>"));
        assert!(index.contains("Twice (+910003334444)"));
        assert!(index.contains("440001112222@s.whatsapp.net"));
        assert!(index.contains("910005556666@s.whatsapp.net"));
        assert!(index.contains("910007778888@s.whatsapp.net"));
        assert!(index.contains("910001112222@g.us"));
        assert!(index.contains("Invented chat"));
        assert!(index.contains("Raw Match (+910009990000)"));

        let group = fs::read_to_string(result.folder.join("chat-1-1.html")).expect("group page");
        assert!(group.contains("Invented chat"));
        assert!(group.contains(escaped));
        assert!(!group.contains("<b>\"x\"&'y'</b>"));
        assert!(group.contains("910001112222@g.us"));

        let direct = fs::read_to_string(result.folder.join("chat-2-1.html")).expect("direct page");
        assert!(direct.contains(&format!("<title>{escaped}</title>")));
        assert!(direct.contains(&format!("<h1 dir=\"auto\">{escaped}</h1>")));
        assert!(direct.contains(&format!("<p dir=\"auto\">{escaped}</p>")));
        assert!(!direct.contains("<b>\"x\"&'y'</b>"));

        let raw_chat = fs::read_to_string(result.folder.join("chat-8-1.html")).expect("raw page");
        assert_eq!(raw_chat.matches("Raw Match (+910009990000)").count(), 3);
    }

    #[test]
    fn public_export_without_contacts_adds_no_note() {
        let d = tempdir().expect("temp");
        let (file, key) = fixture(d.path(), 1);
        let result = run_export(d.path(), &file, &key, "no-contacts");
        assert!(!result
            .notes
            .iter()
            .any(|note| note == names::CONTACTS_UNREADABLE_NOTE));
        let index = fs::read_to_string(result.folder.join("index.html")).expect("index");
        assert!(!index.contains(names::CONTACTS_UNREADABLE_NOTE));
    }

    #[test]
    fn public_export_handles_broken_and_nonregular_contacts_with_one_note() {
        let sql = sql_with(concat!(
            " INSERT INTO jid VALUES(2,'910001112222','s.whatsapp.net','910001112222@s.whatsapp.net');",
            " INSERT INTO chat VALUES(2,2,NULL);",
            " INSERT INTO message VALUES(1,2,0,0,2,1,0,'hello');",
        ));
        let assert_fallback = |folder: &Path, file: &Path, key: &str, stamp: &str| {
            let result = run_export(folder, file, key, stamp);
            assert_eq!(
                result
                    .notes
                    .iter()
                    .filter(|note| note.as_str() == names::CONTACTS_UNREADABLE_NOTE)
                    .count(),
                1
            );
            let index = fs::read_to_string(result.folder.join("index.html")).expect("index");
            assert_eq!(index.matches(names::CONTACTS_UNREADABLE_NOTE).count(), 1);
            assert!(index.contains("910001112222@s.whatsapp.net"));
            assert!(!index.contains("Private Contact"));
            let page = fs::read_to_string(result.folder.join("chat-2-1.html")).expect("page");
            assert!(page.contains("910001112222@s.whatsapp.net"));
            assert!(!page.contains("Private Contact"));
        };

        let broken = tempdir().expect("broken");
        let (file, key) = encrypted(broken.path(), &sql);
        fs::create_dir_all(broken.path().join("Personal")).expect("personal dir");
        let valid_line =
            serde_json::to_string(&contact(1, Some("Private Contact"), &["+910001112222"]))
                .expect("contact json");
        let path = broken.path().join("Personal/contacts.jsonl");
        let bytes = format!("{valid_line}\nnot valid json\n");
        fs::write(&path, bytes.as_bytes()).expect("write broken contacts");
        assert_fallback(broken.path(), &file, &key, "broken");
        assert_eq!(fs::read(&path).expect("contacts after"), bytes.as_bytes());

        let folder_case = tempdir().expect("folder case");
        let (file, key) = encrypted(folder_case.path(), &sql);
        fs::create_dir_all(folder_case.path().join("Personal/contacts.jsonl")).expect("mkdir");
        assert_fallback(folder_case.path(), &file, &key, "dir");

        #[cfg(unix)]
        {
            let link_case = tempdir().expect("link case");
            let (file, key) = encrypted(link_case.path(), &sql);
            let personal = link_case.path().join("Personal");
            fs::create_dir_all(&personal).expect("personal dir");
            let target = link_case.path().join("outside-contacts.jsonl");
            fs::write(&target, format!("{valid_line}\n")).expect("target");
            std::os::unix::fs::symlink(&target, personal.join("contacts.jsonl")).expect("link");
            assert_fallback(link_case.path(), &file, &key, "symlink");
        }
    }

    #[test]
    fn public_export_stop_while_reading_contacts_leaves_no_export() {
        let d = tempdir().expect("temp");
        let (file, key_text) = fixture(d.path(), 1);
        write_contacts(d.path(), &[contact(1, Some("One"), &["+910001112222"])]);
        let key = Key::parse(&key_text).expect("key");
        let error = export(
            d.path(),
            &file,
            &key,
            "stop-contacts",
            Arc::new(AtomicBool::new(true)),
            |_| {},
        )
        .expect_err("stop leaves no export");
        assert!(matches!(
            error.downcast_ref::<crate::adb::Error>(),
            Some(crate::adb::Error::Stopped)
        ));
        assert!(!d.path().join("Exports/WhatsApp stop-contacts").exists());
        assert_unfinished_empty(d.path());
    }
}
