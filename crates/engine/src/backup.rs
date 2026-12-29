//! Lists the phone's shared storage, copies it, and checks every copy against the phone.

use crate::adb::{quote, Error, Server, Sync, MAX_COMMAND, MAX_PATH};
use crate::folder::{is_ascii_digits, put_in_place, write_json_atomic, FolderLock, Parts};
use crate::kinds::{kind_of, Kind};
use crate::names::{as_text, local_path, Taken};
use crate::personal::save::{save_personal, PersonalKind, PersonalProgress, PersonalResult};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const BATCH_FILES: usize = 200;
const BATCH_BYTES: u64 = 256 * 1024 * 1024;
// Closes a batch after five seconds so a stop or an unplugged cable loses little
// work, at the price of one more checksum call.
const BATCH_TIME: Duration = Duration::from_secs(5);
const LISTING_PREFIX: &[u8] = b"{ s=$( { { find ";
const LISTING_SUFFIX: &[u8] =
    br#" -type f -print0; echo $? >&3; } | xargs -0 -r -s 65536 sh -c 'stat -c "//%s/%Y/%n" "$@"; [ $? -le 1 ] || exit 255' sh >&4; } 3>&1 ); x=$?; } 4>&1; [ "${s:-255}" -gt 1 ] && exit "${s:-255}"; [ "$x" -eq 0 ] || exit 125; exit "$s""#;
const SPACE_MARGIN: u64 = 512 * 1024 * 1024;
const CATALOG: &str = "catalog.jsonl";
const INFO_FILE: &str = "moota.json";
const REPORT_FILE: &str = "last-report.json";
const FORMAT_VERSION: u32 = 1;
const DAMAGED_INFO: &str =
    "moota.json in this folder is damaged. Leave it as it is and choose another folder";
const ETA_MIN_ELAPSED: Duration = Duration::from_secs(3);
const ETA_MIN_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Root {
    pub path: Vec<u8>,
    /// The folder this storage gets in the backup.
    pub label: String,
}

#[derive(Debug, Clone)]
pub struct PhoneFile {
    pub path: Vec<u8>,
    pub size: u64,
    pub modified: i64,
    pub kind: Kind,
    /// Path inside the backup's Files folder, before safe names are applied.
    relative: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KindTotal {
    pub kind: Kind,
    pub files: usize,
    pub bytes: u64,
}

#[derive(Debug, Default)]
pub struct Scan {
    pub roots: Vec<Root>,
    pub files: Vec<PhoneFile>,
    /// What the phone said about folders and files it would not open.
    pub refused: Vec<String>,
    /// Whole storages that could not be listed and were not copied.
    pub skipped: Vec<String>,
}

impl Scan {
    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }

    pub fn kinds(&self) -> Vec<KindTotal> {
        kind_totals(self.files.iter())
    }
}

fn kind_totals<'a>(files: impl IntoIterator<Item = &'a PhoneFile>) -> Vec<KindTotal> {
    let mut totals = [0usize; Kind::ALL.len()];
    let mut sizes = [0u64; Kind::ALL.len()];
    for file in files {
        let idx = file.kind as usize;
        totals[idx] += 1;
        sizes[idx] = sizes[idx].saturating_add(file.size);
    }
    Kind::ALL
        .into_iter()
        .enumerate()
        .filter_map(|(i, kind)| {
            (totals[i] > 0).then_some(KindTotal {
                kind,
                files: totals[i],
                bytes: sizes[i],
            })
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Phone {
    pub serial: String,
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupRecord {
    pub started: u64,
    pub ended: Option<u64>,
    pub finished: bool,
    #[serde(default)]
    pub problems: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupInfo {
    pub format_version: u32,
    pub phone: Phone,
    pub backups: Vec<BackupRecord>,
}

/// One finished, checked copy. The catalog holds one of these per line.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub(crate) phone: String,
    pub(crate) local: String,
    pub(crate) size: u64,
    pub(crate) modified: i64,
    pub(crate) sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Problem {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Report {
    pub finished: bool,
    pub found: usize,
    pub copied: usize,
    pub copied_bytes: u64,
    pub already_had: usize,
    pub kinds: Vec<Kind>,
    pub left_out: Vec<KindTotal>,
    pub failed: Vec<Problem>,
    pub refused: Vec<String>,
    pub skipped: Vec<String>,
    pub personal: Vec<PersonalResult>,
    pub personal_left_out: Vec<PersonalKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub kind: Kind,
    pub done_files: usize,
    pub total_files: usize,
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub seconds_left: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personal: Option<PersonalProgress>,
}

struct ProgressTracker {
    kind: Kind,
    done_files: usize,
    total_files: usize,
    done_bytes: u64,
    total_bytes: u64,
    run_done_bytes: u64,
    started: Instant,
}

impl ProgressTracker {
    fn record_chunk(&mut self, bytes: u64, file_size: u64, accounted: &mut u64) {
        self.run_done_bytes = self.run_done_bytes.saturating_add(bytes);
        let allowed = file_size.saturating_sub(*accounted);
        let delta = bytes.min(allowed);
        *accounted += delta;
        self.done_bytes = self.done_bytes.saturating_add(delta).min(self.total_bytes);
    }

    fn finish_file(&mut self, file_size: u64, accounted: u64) {
        let remaining = file_size.saturating_sub(accounted);
        self.done_bytes = self
            .done_bytes
            .saturating_add(remaining)
            .min(self.total_bytes);
        self.done_files = self.done_files.saturating_add(1).min(self.total_files);
    }

    fn snapshot(&self) -> Progress {
        Progress {
            kind: self.kind,
            done_files: self.done_files,
            total_files: self.total_files,
            done_bytes: self.done_bytes,
            total_bytes: self.total_bytes,
            seconds_left: estimate_seconds_left(
                self.run_done_bytes,
                self.total_bytes,
                self.done_bytes,
                self.started.elapsed(),
            ),
            personal: None,
        }
    }
}

/// Estimates seconds remaining using only bytes moved and time passed in this run.
/// Returns `None` until 3 seconds and 1 MiB have passed, or when done.
fn estimate_seconds_left(
    run_done_bytes: u64,
    total_bytes: u64,
    done_bytes: u64,
    elapsed: Duration,
) -> Option<u64> {
    let remaining = total_bytes.checked_sub(done_bytes)?;
    if remaining == 0 || elapsed < ETA_MIN_ELAPSED || run_done_bytes < ETA_MIN_BYTES {
        return None;
    }
    let elapsed_ms = elapsed.as_millis();
    let moved = u128::from(run_done_bytes);
    // `moved` is at most u64::MAX, so `moved * 1000` cannot overflow u128.
    let denom = moved * 1000;
    let secs = match u128::from(remaining).checked_mul(elapsed_ms) {
        Some(num) => num.div_ceil(denom),
        None => {
            let elapsed_secs = u128::from(elapsed.as_secs());
            let whole = (u128::from(remaining) / moved).saturating_mul(elapsed_secs);
            // Both factors are at most u64::MAX, so their product always fits in u128.
            let extra = ((u128::from(remaining) % moved) * elapsed_secs).div_ceil(moved);
            whole.saturating_add(extra)
        }
    };
    Some(u64::try_from(secs).unwrap_or(u64::MAX))
}

/// Returns free bytes for `folder`, or for its nearest existing parent if it does not exist yet.
pub fn free_space(folder: &Path) -> Result<u64> {
    let mut current = folder;
    loop {
        if current.exists() {
            return fs4::available_space(current)
                .with_context(|| format!("could not check free space for {}", folder.display()));
        }
        match current.parent() {
            Some(parent) if parent != current => current = parent,
            _ => {
                return fs4::available_space(folder).with_context(|| {
                    format!("could not check free space for {}", folder.display())
                });
            }
        }
    }
}

fn folder_name(raw: &str) -> String {
    let cleaned = raw.replace('/', " ");
    let safe = local_path(&cleaned);
    if safe.is_empty() {
        "Phone".to_string()
    } else {
        safe
    }
}

fn suffix_index(name: &str, base: &str) -> Option<u64> {
    if name == base {
        return Some(1);
    }
    let rest = name.strip_prefix(base)?.strip_prefix(' ')?;
    let n: u64 = rest.parse().ok()?;
    (n >= 2).then_some(n)
}

/// Picks a backup folder under `parent` without creating anything on disk.
/// A folder already used for this phone wins; folders belonging to another phone,
/// damaged records, and non-directories are skipped.
pub fn suggest_folder(parent: &Path, serial: &str, model: Option<&str>) -> Result<PathBuf> {
    if fs::symlink_metadata(parent).is_ok_and(|m| !m.is_dir()) {
        bail!(
            "could not use {} as the backup folder because it is not a folder. \
             Choose another folder",
            parent.display()
        );
    }
    let raw = model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .or_else(|| {
            let s = serial.trim();
            (!s.is_empty()).then_some(s)
        })
        .unwrap_or("Phone");
    let base_name = folder_name(raw);

    // Prefer an existing folder already belonging to this phone, lowest suffix first.
    if let Ok(entries) = fs::read_dir(parent) {
        let mut existing: Option<(u64, PathBuf)> = None;
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let Some(n) = suffix_index(&name, &base_name) else {
                continue;
            };
            if fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir())
                && matches!(read_info(&path), Ok(Some(info)) if info.phone.serial == serial)
                && existing.as_ref().is_none_or(|(best, _)| n < *best)
            {
                existing = Some((n, path));
            }
        }
        if let Some((_, path)) = existing {
            return Ok(path);
        }
    }

    for n in 1..=999u64 {
        let name = if n == 1 {
            base_name.clone()
        } else {
            format!("{base_name} {n}")
        };
        let candidate = parent.join(name);
        let is_file_or_link = fs::symlink_metadata(&candidate).is_ok_and(|m| !m.is_dir());
        if !is_file_or_link && matches!(read_info(&candidate), Ok(None)) {
            return Ok(candidate);
        }
    }
    bail!(
        "could not find a free backup folder under {}. Choose another folder",
        parent.display()
    )
}

/// Reads `moota.json` from a backup folder. Returns `Ok(None)` when the folder has none yet.
pub fn read_info(folder: &Path) -> Result<Option<BackupInfo>> {
    let path = folder.join(INFO_FILE);
    let raw = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).context("could not read moota.json"),
    };
    let value: serde_json::Value = serde_json::from_slice(&raw).context(DAMAGED_INFO)?;
    if let Some(version) = value
        .get("formatVersion")
        .and_then(|v| v.as_u64())
        .filter(|&v| v > u64::from(FORMAT_VERSION))
    {
        bail!(
            "this backup was made by a newer version of Moota (format {version}). \
             Update Moota to open it"
        );
    }
    let info: BackupInfo = serde_json::from_value(value).context(DAMAGED_INFO)?;
    if info.format_version == 0 {
        bail!("{DAMAGED_INFO}");
    }
    Ok(Some(info))
}

/// Builds the shell command that lists every regular file under `root`.
///
/// Names go in batches because a phone with many files can pass the kernel's limit.
/// `find`'s own status travels on descriptor 3, since a pipeline only gives the last
/// command's status. `sh` stands between `xargs` and `stat` because toybox's `xargs`
/// returns 0 when the command it ran was killed; exiting 255 makes `xargs` give up.
/// So `stat`'s ordinary complaints (status 1) are not in `xargs`' status, and any
/// other `xargs` status means the listing is not complete.
fn listing_command(root: &[u8]) -> Vec<u8> {
    let mut command = LISTING_PREFIX.to_vec();
    command.extend(quote(root));
    // No path from find contains "//", so it marks the start of each record safely,
    // even if a file name holds a line break.
    command.extend(LISTING_SUFFIX);
    command
}

pub fn scan(server: &Server, serial: &str) -> Result<Scan> {
    let mut scan = Scan {
        roots: find_roots(server, serial)?,
        ..Scan::default()
    };
    for (index, root) in scan.roots.iter().enumerate() {
        server.check_stopped()?;
        let is_sd = index > 0;
        let command = listing_command(&root.path);
        let out = server.shell(serial, &command, server.command_quiet_limit())?;
        let complaints = String::from_utf8_lossy(&out.stderr);
        let complaints: Vec<_> = complaints
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        // Check status before parsing so a killed SD card's half record skips only that card.
        if out.status > 1 {
            let reason = status_reason(out.status, &complaints);
            if is_sd {
                scan.skipped.push(skipped_root(root, &reason));
                continue;
            }
            bail!(
                "the phone could not finish listing {} ({reason})",
                as_text(&root.path)
            );
        }
        let before = scan.files.len();
        parse_listing(&out.stdout, root, &mut scan.files)?;
        if let Some(reason) = listing_failure(out.status, scan.files.len() - before, &complaints) {
            if is_sd {
                scan.files.truncate(before);
                scan.skipped.push(skipped_root(root, &reason));
                continue;
            }
            bail!(
                "the phone could not finish listing {} ({reason})",
                as_text(&root.path)
            );
        }
        scan.refused
            .extend(complaints.into_iter().map(String::from));
    }
    Ok(scan)
}

fn status_reason(status: u8, complaints: &[&str]) -> String {
    match complaints.first() {
        Some(first) => format!("exit status {status}: {first}"),
        None => format!("exit status {status}"),
    }
}

fn skipped_root(root: &Root, reason: &str) -> String {
    format!("{} ({}): {reason}", root.label, as_text(&root.path))
}

/// Status 0 or 1 with stderr complaints is normal on Android; anything above 1 means
/// find did not finish (for example, killed with 137 or 143).
fn listing_failure(status: u8, files_found: usize, complaints: &[&str]) -> Option<String> {
    if status > 1 {
        return Some(status_reason(status, complaints));
    }
    if status != 0 && complaints.is_empty() {
        return Some(format!("exit status {status}"));
    }
    if files_found == 0 && !complaints.is_empty() {
        return Some(complaints[0].to_string());
    }
    None
}

fn find_roots(server: &Server, serial: &str) -> Result<Vec<Root>> {
    let out = server.shell(
        serial,
        b"readlink -f /sdcard; ls -1 /storage",
        server.command_quiet_limit(),
    )?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut lines = text.lines();
    let internal = lines.next().unwrap_or("").trim();
    if !internal.starts_with('/') {
        bail!("could not find the phone's storage; unlock the phone and try again");
    }
    let mut roots = vec![Root {
        path: internal.into(),
        label: "Internal storage".into(),
    }];
    for name in lines
        .map(str::trim)
        .filter(|n| !n.is_empty() && *n != "emulated" && *n != "self")
    {
        roots.push(Root {
            path: format!("/storage/{name}").into_bytes(),
            label: format!("SD card {name}"),
        });
    }
    Ok(roots)
}

fn parse_listing(listing: &[u8], root: &Root, files: &mut Vec<PhoneFile>) -> Result<()> {
    if listing.is_empty() {
        return Ok(());
    }
    let mut starts: Vec<usize> = vec![0];
    starts.extend(
        listing
            .windows(3)
            .enumerate()
            .filter(|(_, w)| *w == b"\n//")
            .map(|(i, _)| i + 1),
    );
    for (i, &start) in starts.iter().enumerate() {
        let end = starts.get(i + 1).copied().unwrap_or(listing.len());
        let record = listing[start..end]
            .strip_suffix(b"\n")
            .unwrap_or(&listing[start..end]);
        let file = parse_record(record, root).with_context(|| {
            format!(
                "the phone sent a line that makes no sense: {}",
                as_text(record)
            )
        })?;
        files.push(file);
    }
    Ok(())
}

fn parse_record(record: &[u8], root: &Root) -> Option<PhoneFile> {
    let mut parts = record.strip_prefix(b"//")?.splitn(3, |&b| b == b'/');
    let size = std::str::from_utf8(parts.next()?).ok()?.parse().ok()?;
    let modified = std::str::from_utf8(parts.next()?).ok()?.parse().ok()?;
    let path = parts.next()?.to_vec();
    let inside = path.strip_prefix(root.path.as_slice())?;
    let relative = format!("{}{}", root.label, as_text(inside));
    let kind = kind_of(&relative);
    Some(PhoneFile {
        path,
        size,
        modified,
        kind,
        relative,
    })
}

/// Copies the chosen kinds from `scan` into `folder`. Files already copied and unchanged are
/// left alone. Both `moota.json` and `last-report.json` are updated atomically on success and
/// on error.
pub fn run(
    server: &Server,
    phone: &Phone,
    scan: &Scan,
    kinds: &[Kind],
    personal: &[PersonalKind],
    folder: &Path,
    progress: &mut dyn FnMut(&Progress),
) -> Result<Report> {
    server.check_stopped()?;
    let chosen: Vec<Kind> = Kind::ALL
        .into_iter()
        .filter(|k| kinds.contains(k))
        .collect();
    let chosen_personal: Vec<PersonalKind> = PersonalKind::ALL
        .into_iter()
        .filter(|kind| personal.contains(kind))
        .collect();
    if chosen.is_empty() && chosen_personal.is_empty() {
        bail!("choose at least one kind of file to back up");
    }
    // Check before creating the folder or lock file so a foreign or unreadable folder is untouched.
    if let Some(existing) = read_info(folder)? {
        check_phone(&existing, phone)?;
    }

    fs::create_dir_all(folder).with_context(|| format!("could not create {}", folder.display()))?;
    // On Windows this also lifts the 260-character limit on paths.
    let folder = fs::canonicalize(folder)?;
    let _lock = FolderLock::take(&folder)?;
    crate::whatsapp::clear_leftovers_and_empty_dir(&folder.join("Unfinished"))?;

    let mut info = match read_info(&folder)? {
        Some(mut existing) => {
            check_phone(&existing, phone)?;
            if phone.model.is_some() {
                existing.phone.model = phone.model.clone();
            }
            existing
        }
        None => BackupInfo {
            format_version: FORMAT_VERSION,
            phone: phone.clone(),
            backups: Vec::new(),
        },
    };
    let started = now_secs()?;
    remove_leftover_json_temps(&folder)?;
    info.backups.push(BackupRecord {
        started,
        ended: None,
        finished: false,
        problems: 0,
    });
    let record_index = info.backups.len() - 1;
    write_json_atomic(&folder.join(INFO_FILE), &info).context("could not save moota.json")?;

    let mut selected = Vec::new();
    let mut left_out = Vec::new();
    for file in &scan.files {
        if chosen.contains(&file.kind) {
            selected.push(file);
        } else {
            left_out.push(file);
        }
    }
    // Stable sort keeps listing order within each kind while grouping by kind.
    selected.sort_by_key(|f| f.kind);

    let mut report = Report {
        found: selected.len(),
        kinds: chosen.clone(),
        left_out: kind_totals(left_out),
        refused: scan.refused.clone(),
        skipped: scan.skipped.clone(),
        personal_left_out: PersonalKind::ALL
            .into_iter()
            .filter(|kind| !chosen_personal.contains(kind))
            .collect(),
        ..Report::default()
    };

    let result = (|| {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_secs()
            .to_string();
        save_personal(
            server,
            &phone.serial,
            &folder,
            &stamp,
            &chosen_personal,
            &mut report.personal,
            &mut |personal_progress| {
                progress(&Progress {
                    kind: chosen.first().copied().unwrap_or(Kind::Other),
                    done_files: 0,
                    total_files: 0,
                    done_bytes: 0,
                    total_bytes: 0,
                    seconds_left: None,
                    personal: Some(personal_progress.clone()),
                });
            },
        )?;
        if !chosen.is_empty() {
            let mut job = Job::open(server, &phone.serial, &folder)?;
            job.copy_all(&selected, &chosen, &mut report, progress)?;
        }
        Ok(())
    })();
    report.finished = result.is_ok();
    if let Some(entry) = info.backups.get_mut(record_index) {
        entry.ended = Some(now_secs().unwrap_or(started));
        entry.finished = result.is_ok();
        entry.problems = report
            .failed
            .len()
            .saturating_add(report.refused.len())
            .saturating_add(report.skipped.len())
            .saturating_add(
                report
                    .personal
                    .iter()
                    .map(|result| usize::from(result.refused.is_some()) + result.problems.len())
                    .fold(0usize, usize::saturating_add),
            );
    }
    let save_info =
        write_json_atomic(&folder.join(INFO_FILE), &info).context("could not save moota.json");
    let save_report =
        write_json_atomic(&folder.join(REPORT_FILE), &report).context("could not save the report");
    match result {
        Ok(()) => {
            save_info?;
            save_report?;
            Ok(report)
        }
        Err(err) => {
            // Never let a problem saving metadata at the end hide the copy's own error.
            let _ = save_info;
            let _ = save_report;
            Err(err)
        }
    }
}

fn check_phone(info: &BackupInfo, phone: &Phone) -> Result<()> {
    if info.phone.serial != phone.serial {
        let owner = info
            .phone
            .model
            .as_deref()
            .filter(|m| !m.is_empty())
            .unwrap_or(&info.phone.serial);
        bail!("this folder holds the backup of another phone ({owner}). Choose another folder");
    }
    Ok(())
}

fn now_secs() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("the computer's clock is set before 1970")?
        .as_secs())
}

struct Job<'a> {
    server: &'a Server,
    serial: &'a str,
    folder: &'a Path,
    known: HashMap<String, Entry>,
    local_counts: HashMap<String, usize>,
    taken: Taken,
    catalog: File,
    sync: Option<Sync>,
    stamp: String,
    parts: Parts,
    batch_time: Duration,
}

impl Drop for Job<'_> {
    fn drop(&mut self) {
        let _ = self.catalog.sync_data();
        self.parts.clean();
    }
}

struct Todo<'a> {
    file: &'a PhoneFile,
    accounted: u64,
}

struct Pending<'a> {
    file: &'a PhoneFile,
    part: PathBuf,
    sha256: String,
    size: u64,
    accounted: u64,
}

impl<'a> Job<'a> {
    fn open(server: &'a Server, serial: &'a str, folder: &'a Path) -> Result<Self> {
        let known = read_catalog(&folder.join(CATALOG))?;
        let mut taken = Taken::default();
        let mut local_counts = HashMap::new();
        for entry in known.values() {
            taken.add(&entry.local);
            *local_counts.entry(entry.local.clone()).or_insert(0) += 1;
        }
        let catalog = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(folder.join(CATALOG))?;
        let parts = Parts::open(folder)?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_secs()
            .to_string();
        Ok(Job {
            server,
            serial,
            folder,
            known,
            local_counts,
            taken,
            catalog,
            sync: None,
            stamp,
            parts,
            batch_time: BATCH_TIME,
        })
    }

    fn copy_all(
        &mut self,
        selected: &[&PhoneFile],
        chosen: &[Kind],
        report: &mut Report,
        progress: &mut dyn FnMut(&Progress),
    ) -> Result<()> {
        let mut todo = Vec::new();
        let mut already_bytes = 0u64;
        let mut todo_bytes = 0u64;
        let mut total_bytes = 0u64;
        for &file in selected {
            total_bytes = total_bytes.saturating_add(file.size);
            if self.is_copied(file) {
                already_bytes = already_bytes.saturating_add(file.size);
            } else {
                todo_bytes = todo_bytes.saturating_add(file.size);
                todo.push(file);
            }
        }
        report.already_had = selected.len() - todo.len();
        let free = fs4::available_space(self.folder)?;
        if todo_bytes.saturating_add(SPACE_MARGIN) > free {
            bail!(
                "not enough space: the backup needs {} and {} is free",
                human(todo_bytes.saturating_add(SPACE_MARGIN)),
                human(free)
            );
        }

        let initial_kind = todo
            .first()
            .or_else(|| selected.first())
            .map(|f| f.kind)
            .or_else(|| chosen.first().copied())
            .unwrap_or(Kind::Other);
        let mut tracker = ProgressTracker {
            kind: initial_kind,
            done_files: report.already_had,
            total_files: selected.len(),
            done_bytes: already_bytes,
            total_bytes,
            run_done_bytes: 0,
            started: Instant::now(),
        };
        // Send one progress update before touching the first file so the bar starts accurately.
        progress(&tracker.snapshot());

        let mut rest = todo.as_slice();
        while !rest.is_empty() {
            self.server.check_stopped()?;
            let slice = &rest[..batch_len(rest)];
            tracker.kind = slice[0].kind;
            let batch: Vec<Todo<'_>> = slice
                .iter()
                .map(|&file| Todo { file, accounted: 0 })
                .collect();
            let (again, taken) = self.copy_batch(batch, report, &mut tracker, progress, true)?;
            debug_assert!(taken > 0);
            rest = &rest[taken..];
            if !again.is_empty() {
                self.server.check_stopped()?;
                // A file can change while it is being read. One more try settles most of these.
                let (leftover, _) =
                    self.copy_batch(again, report, &mut tracker, progress, false)?;
                debug_assert!(leftover.is_empty());
            }
            progress(&tracker.snapshot());
        }
        self.parts.clean();
        Ok(())
    }

    fn is_copied(&self, file: &PhoneFile) -> bool {
        self.known.get(&catalog_key(&file.path)).is_some_and(|e| {
            e.size == file.size
                && e.modified == file.modified
                && fs::symlink_metadata(self.files_path(&e.local))
                    .is_ok_and(|m| m.is_file() && !m.file_type().is_symlink() && m.len() == e.size)
        })
    }

    fn files_path(&self, local: &str) -> PathBuf {
        let mut path = self.folder.join("Files");
        path.extend(local.split('/'));
        path
    }

    /// Copies a batch, then asks the phone for checksums. Returns the files worth another try
    /// and how many files were taken from `batch`.
    fn copy_batch<'f>(
        &mut self,
        batch: Vec<Todo<'f>>,
        report: &mut Report,
        tracker: &mut ProgressTracker,
        progress: &mut dyn FnMut(&Progress),
        may_retry: bool,
    ) -> Result<(Vec<Todo<'f>>, usize)> {
        let mut pending = Vec::new();
        let batch_started = Instant::now();
        let mut taken_count = 0usize;
        for mut todo in batch {
            // Only limit first-try batches and only between files; retried leftovers have
            // nowhere to be put back.
            if may_retry && taken_count > 0 && batch_started.elapsed() >= self.batch_time {
                break;
            }
            self.server.check_stopped()?;
            taken_count += 1;
            let file = todo.file;
            if file.path.len() > MAX_PATH {
                report.failed.push(Problem {
                    path: as_text(&file.path),
                    reason: format!(
                        "its path is too long for adb to send ({} bytes, the limit is {MAX_PATH})",
                        file.path.len()
                    ),
                });
                tracker.finish_file(file.size, todo.accounted);
                continue;
            }
            let (part, out) = self.parts.create().map_err(Error::Local)?;
            match self.fetch(file, out, tracker, &mut todo.accounted, progress, may_retry) {
                Ok((sha256, size)) => pending.push(Pending {
                    file,
                    part,
                    sha256,
                    size,
                    accounted: todo.accounted,
                }),
                Err(Error::Refused(reason)) => {
                    self.sync = None;
                    let _ = self.parts.delete(&part);
                    report.failed.push(Problem {
                        path: as_text(&file.path),
                        reason,
                    });
                    tracker.finish_file(file.size, todo.accounted);
                }
                Err(e) => return Err(e.into()),
            }
        }

        let files: Vec<(&[u8], u64)> = pending
            .iter()
            .map(|p| (p.file.path.as_slice(), p.size.max(p.file.size)))
            .collect();
        let sums = self.phone_sums(&files)?;
        let mut again = Vec::new();
        for (item, sum) in pending.into_iter().zip(sums) {
            if sum.as_deref() == Some(item.sha256.as_str()) {
                match self.keep(&item) {
                    Ok(()) => {
                        report.copied += 1;
                        report.copied_bytes += item.size;
                        tracker.finish_file(item.file.size, item.accounted);
                    }
                    Err(err) if is_local_path_too_long(&err) => {
                        let _ = self.parts.delete(&item.part);
                        report.failed.push(Problem {
                            path: as_text(&item.file.path),
                            reason: "its path is too long to save on this computer; a backup folder with a shorter path may help".into(),
                        });
                        tracker.finish_file(item.file.size, item.accounted);
                    }
                    Err(err) => return Err(err),
                }
            } else {
                self.parts.delete(&item.part)?;
                if may_retry {
                    again.push(Todo {
                        file: item.file,
                        accounted: item.accounted,
                    });
                } else {
                    let reason = match sum {
                        Some(_) => "it kept changing while it was being copied",
                        None => "the phone could not read it back for checking",
                    };
                    report.failed.push(Problem {
                        path: as_text(&item.file.path),
                        reason: reason.into(),
                    });
                    tracker.finish_file(item.file.size, item.accounted);
                }
            }
        }
        self.catalog.sync_data()?;
        Ok((again, taken_count))
    }

    fn fetch(
        &mut self,
        file: &PhoneFile,
        mut out: File,
        tracker: &mut ProgressTracker,
        accounted: &mut u64,
        progress: &mut dyn FnMut(&Progress),
        count: bool,
    ) -> std::result::Result<(String, u64), Error> {
        let mut hash = Sha256::new();
        let mut size = 0u64;
        if self.sync.is_none() {
            self.sync = Some(self.server.sync(self.serial)?);
        }
        let sync = self.sync.as_mut().expect("opened above");
        sync.receive(&file.path, |piece| {
            hash.update(piece);
            out.write_all(piece)?;
            size += piece.len() as u64;
            if count {
                tracker.record_chunk(piece.len() as u64, file.size, accounted);
                progress(&tracker.snapshot());
            }
            Ok(())
        })?;
        if let Ok(seconds) = u64::try_from(file.modified) {
            // A wrong date is not worth failing a good copy; the catalog keeps the real one.
            let _ = out.set_modified(UNIX_EPOCH + Duration::from_secs(seconds));
        }
        out.sync_data().map_err(Error::Local)?;
        Ok((format!("{:x}", hash.finalize()), size))
    }

    /// Asks the phone to checksum files, in order. `None` means the phone could not read one.
    fn phone_sums(&self, files: &[(&[u8], u64)]) -> Result<Vec<Option<String>>> {
        let mut sums = Vec::with_capacity(files.len());
        let mut rest = files;
        while !rest.is_empty() {
            self.server.check_stopped()?;
            let (command, count, largest) = checksum_command(rest);
            let out = self.server.shell(
                self.serial,
                &command,
                self.server.checksum_quiet_limit(largest),
            )?;
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            let lines: Vec<&str> = text.lines().collect();
            if lines.len() != count {
                bail!(
                    "the phone returned {} checksums for {count} files",
                    lines.len()
                );
            }
            sums.extend(lines.iter().map(|line| {
                let sum = line.split_whitespace().next().unwrap_or("");
                (sum.len() == 64).then(|| sum.to_string())
            }));
            rest = &rest[count..];
        }
        Ok(sums)
    }

    /// Moves a checked copy into place. An older copy of the same file is kept, never overwritten.
    fn keep(&mut self, item: &Pending) -> Result<()> {
        self.server.check_stopped()?;
        let key = catalog_key(&item.file.path);
        let local = match self.known.get(&key) {
            Some(entry) if self.local_counts.get(&entry.local).copied().unwrap_or(0) <= 1 => {
                entry.local.clone()
            }
            None => self.free_name(&local_path(&item.file.relative)),
            Some(_) => self.free_name(&local_path(&item.file.relative)),
        };
        let target = self.files_path(&local);
        put_in_place(self.folder, &self.stamp, &local, &item.part, &target)?;
        self.parts.placed(&item.part);
        let entry = Entry {
            phone: key.clone(),
            local,
            size: item.size,
            modified: item.file.modified,
            sha256: item.sha256.clone(),
        };
        append_catalog_entry(&mut self.catalog, &entry)?;
        if let Some(previous) = self.known.insert(key, entry.clone()) {
            if let Some(count) = self.local_counts.get_mut(&previous.local) {
                *count = count.saturating_sub(1);
            }
        }
        *self.local_counts.entry(entry.local).or_insert(0) += 1;
        Ok(())
    }

    /// Picks a name no other phone file uses, and that no file already on disk has.
    fn free_name(&mut self, wanted: &str) -> String {
        loop {
            let name = self.taken.claim(wanted);
            if !self.files_path(&name).exists() {
                return name;
            }
        }
    }
}

/// Valid UTF-8 paths keep themselves as keys. Invalid UTF-8 gets a prefix no real
/// phone path can have, so `a\xFFb` and `a%FFb` can never collide.
fn catalog_key(path: &[u8]) -> String {
    match std::str::from_utf8(path) {
        Ok(text) => text.to_string(),
        Err(_) => {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            let mut key = String::with_capacity(6 + path.len() * 2);
            key.push_str("bytes:");
            for &b in path {
                key.push(HEX[(b >> 4) as usize] as char);
                key.push(HEX[(b & 0xf) as usize] as char);
            }
            key
        }
    }
}

fn is_our_json_temp_name(name: &OsStr) -> bool {
    let Some(text) = name.to_str() else {
        return false;
    };
    let Some(rest) = text
        .strip_prefix(".moota.json.")
        .or_else(|| text.strip_prefix(".last-report.json."))
    else {
        return false;
    };
    let Some(middle) = rest.strip_suffix(".tmp") else {
        return false;
    };
    let Some((pid, n)) = middle.split_once('.') else {
        return false;
    };
    is_ascii_digits(pid) && is_ascii_digits(n)
}

fn remove_leftover_json_temps(folder: &Path) -> Result<()> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("could not read {}", folder.display())),
    };
    for entry in entries {
        let entry = entry.with_context(|| format!("could not read {}", folder.display()))?;
        if !is_our_json_temp_name(&entry.file_name()) {
            continue;
        }
        let path = entry.path();
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
            fs::remove_file(&path)
                .with_context(|| format!("could not remove leftover {}", path.display()))?;
        }
    }
    Ok(())
}

fn is_local_path_too_long(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::InvalidFilename)
    })
}

/// Builds one checksum shell command for a prefix of `files` that fits within `MAX_COMMAND`.
/// Returns the command bytes, how many files it covers, and the largest file size in it.
fn checksum_command(files: &[(&[u8], u64)]) -> (Vec<u8>, usize, u64) {
    let mut command = b"for f in".to_vec();
    let mut count = 0;
    let mut largest = 0u64;
    for &(path, size) in files {
        let word = quote(path);
        if count > 0 && command.len() + word.len() > MAX_COMMAND {
            break;
        }
        command.push(b' ');
        command.extend(word);
        largest = largest.max(size);
        count += 1;
    }
    command.extend(b"; do sha256sum < \"$f\" || echo unreadable; done");
    (command, count, largest)
}

fn batch_len(files: &[&PhoneFile]) -> usize {
    let Some(first) = files.first() else {
        return 0;
    };
    let kind = first.kind;
    let mut bytes = 0u64;
    let mut count = 0;
    for file in files.iter().take(BATCH_FILES) {
        if file.kind != kind {
            break;
        }
        bytes = bytes.saturating_add(file.size);
        if count > 0 && bytes > BATCH_BYTES {
            break;
        }
        count += 1;
    }
    count
}

pub(crate) fn read_catalog(path: &Path) -> Result<HashMap<String, Entry>> {
    let mut known = HashMap::new();
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(known),
        Err(e) => return Err(e).context("could not read the backup's catalog"),
    };
    for line in BufReader::new(file).split(b'\n') {
        // A line cut short by a crash is skipped. Its file is copied again under a new name.
        if let Ok(entry) = serde_json::from_slice::<Entry>(&line?) {
            known.insert(entry.phone.clone(), entry);
        }
    }
    Ok(known)
}

pub(crate) fn hash_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

pub(crate) fn append_catalog_entry(file: &mut File, entry: &Entry) -> Result<()> {
    let end = file.seek(SeekFrom::End(0))?;
    if end > 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0u8; 1];
        file.read_exact(&mut last)?;
        if last[0] != b'\n' {
            file.write_all(b"\n")?;
        }
    }
    file.seek(SeekFrom::End(0))?;
    let mut line = serde_json::to_vec(entry)?;
    line.push(b'\n');
    file.write_all(&line)?;
    Ok(())
}

pub fn human(bytes: u64) -> String {
    let mut value = bytes as f64;
    for unit in ["bytes", "KB", "MB"] {
        if value < 1000.0 {
            return if unit == "bytes" {
                format!("{bytes} bytes")
            } else {
                format!("{value:.1} {unit}")
            };
        }
        value /= 1000.0;
    }
    format!("{value:.1} GB")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn listing_survives_line_breaks_in_names() {
        let root = Root {
            path: b"/s/0".to_vec(),
            label: "Internal storage".into(),
        };
        let mut files = Vec::new();
        parse_listing(b"//5/100/s/0/a\nb.txt\n//0/-1/s/0/c\n", &root, &mut files).unwrap_err();
        files.clear();
        parse_listing(b"//5/100//s/0/a\nb.txt\n//0/-1//s/0/c\n", &root, &mut files).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, b"/s/0/a\nb.txt");
        assert_eq!((files[1].size, files[1].modified), (0, -1));
        assert_eq!(files[1].relative, "Internal storage/c");
    }

    #[test]
    fn sizes_read_well() {
        assert_eq!(human(999), "999 bytes");
        assert_eq!(human(1_500_000), "1.5 MB");
        assert_eq!(human(10_000_000_000), "10.0 GB");
    }

    #[test]
    fn listing_failure_rejects_high_status_even_with_complaints() {
        assert_eq!(listing_failure(0, 0, &[]), None);
        assert_eq!(listing_failure(0, 3, &["Permission denied"]), None);
        assert_eq!(listing_failure(1, 3, &["Permission denied"]), None);
        assert!(listing_failure(1, 3, &[]).is_some());
        assert!(listing_failure(0, 0, &["Permission denied"]).is_some());
        assert!(listing_failure(1, 0, &["Permission denied"]).is_some());
        assert!(listing_failure(137, 3, &["Permission denied"]).is_some());
        assert!(listing_failure(143, 0, &[]).is_some());
    }

    #[cfg(unix)]
    #[test]
    fn checksum_command_quotes_awkward_names_for_real_sh() {
        use std::ffi::OsString;
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        use std::process::Command;

        let dir = tempfile::tempdir().unwrap();
        let names: &[&[u8]] = &[
            b"it's.jpg",
            b"$HOME `id`.jpg",
            b"line1\nline2.jpg",
            b"-dash.jpg",
            b"quote\"slash\\.jpg",
            // macOS APFS rejects invalid UTF-8 file names, so add that case on Linux only.
            #[cfg(target_os = "linux")]
            b"bad\xffname.jpg",
        ];

        let mut paths = Vec::new();
        let mut expected = Vec::new();
        for (i, name) in names.iter().enumerate() {
            let path = dir.path().join(OsStr::from_bytes(name));
            let content = format!("content-{i}").into_bytes();
            fs::write(&path, &content).unwrap();
            let digest = format!("{:x}", Sha256::digest(&content));
            paths.push((path.as_os_str().as_bytes().to_vec(), content.len() as u64));
            expected.push(digest);
        }
        let refs: Vec<(&[u8], u64)> = paths.iter().map(|(p, s)| (p.as_slice(), *s)).collect();
        let (cmd, count, _) = checksum_command(&refs);
        assert_eq!(count, paths.len());

        let mut script =
            b"command -v sha256sum >/dev/null 2>&1 || sha256sum() { shasum -a 256 \"$@\"; }\n"
                .to_vec();
        script.extend(cmd);
        let output = Command::new("sh")
            .arg("-c")
            .arg(OsString::from_vec(script))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let got: Vec<&str> = stdout
            .lines()
            .map(|line| line.split_whitespace().next().unwrap_or(""))
            .collect();
        let expected_refs: Vec<&str> = expected.iter().map(String::as_str).collect();
        assert_eq!(got, expected_refs);
    }

    #[test]
    fn catalog_key_separates_invalid_utf8_from_percent_text() {
        let invalid = catalog_key(b"/storage/emulated/0/a\xffb");
        let literal = catalog_key(b"/storage/emulated/0/a%FFb");
        assert_ne!(invalid, literal);
        assert!(invalid.starts_with("bytes:"));
        assert_eq!(literal, "/storage/emulated/0/a%FFb");
    }

    #[test]
    fn keep_restores_old_copy_when_moving_new_copy_fails() {
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new("127.0.0.1:1".parse().unwrap());
        let mut job = Job::open(&server, "FAKE", dir.path()).unwrap();
        let file = PhoneFile {
            path: b"/storage/emulated/0/note.txt".to_vec(),
            size: 3,
            modified: 1_700_000_001,
            kind: Kind::Documents,
            relative: "Internal storage/note.txt".into(),
        };
        let (part1, mut f) = job.parts.create().unwrap();
        f.write_all(b"one").unwrap();
        drop(f);
        job.keep(&Pending {
            file: &file,
            part: part1,
            sha256: "a".repeat(64),
            size: 3,
            accounted: 3,
        })
        .unwrap();

        let missing = dir.path().join("Unfinished/moota-missing.part");
        let err = job
            .keep(&Pending {
                file: &file,
                part: missing,
                sha256: "b".repeat(64),
                size: 3,
                accounted: 3,
            })
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("could not save"),
            "err was: {err:#}"
        );
        assert_eq!(
            fs::read(dir.path().join("Files/Internal storage/note.txt")).unwrap(),
            b"one"
        );
        let entries = read_catalog(&dir.path().join(CATALOG)).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries.get("/storage/emulated/0/note.txt").unwrap().sha256,
            "a".repeat(64)
        );
        let older = dir.path().join("Older versions");
        assert!(!older.join(&job.stamp).exists());
        assert!(fs::read_dir(&older).map_or(true, |mut r| r.next().is_none()));

        let (part2, mut f) = job.parts.create().unwrap();
        f.write_all(b"two").unwrap();
        drop(f);
        job.keep(&Pending {
            file: &file,
            part: part2,
            sha256: "b".repeat(64),
            size: 3,
            accounted: 3,
        })
        .unwrap();
        assert_eq!(
            fs::read(dir.path().join("Files/Internal storage/note.txt")).unwrap(),
            b"two"
        );
        let old_copy = older.join(&job.stamp).join("Internal storage/note.txt");
        assert_eq!(fs::read(old_copy).unwrap(), b"one");
    }

    #[test]
    fn local_path_too_long_matches_only_invalid_filename() {
        let too_long =
            anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::InvalidFilename))
                .context("could not save file");
        let denied =
            anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
                .context("could not save file");
        let full = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::StorageFull))
            .context("could not save file");
        assert!(is_local_path_too_long(&too_long));
        assert!(!is_local_path_too_long(&denied));
        assert!(!is_local_path_too_long(&full));
    }

    #[test]
    fn estimate_seconds_left_handles_zero_done_and_overflow() {
        let one_mib = 1024 * 1024;
        // Too early or too few bytes moved in this run.
        assert_eq!(
            estimate_seconds_left(one_mib, 10 * one_mib, one_mib, Duration::from_secs(2)),
            None
        );
        assert_eq!(
            estimate_seconds_left(one_mib - 1, 10 * one_mib, one_mib, Duration::from_secs(10)),
            None
        );
        assert_eq!(
            estimate_seconds_left(0, 10 * one_mib, 0, Duration::from_secs(10)),
            None
        );
        assert_eq!(
            estimate_seconds_left(0, 0, 0, Duration::from_secs(10)),
            None
        );
        // Done (or past total).
        assert_eq!(
            estimate_seconds_left(
                5 * one_mib,
                5 * one_mib,
                5 * one_mib,
                Duration::from_secs(5)
            ),
            None
        );
        assert_eq!(
            estimate_seconds_left(
                5 * one_mib,
                5 * one_mib,
                6 * one_mib,
                Duration::from_secs(5)
            ),
            None
        );
        // Normal estimate, rounded up.
        assert_eq!(
            estimate_seconds_left(one_mib, 3 * one_mib, one_mib, Duration::from_secs(4)),
            Some(8)
        );
        assert_eq!(
            estimate_seconds_left(
                2 * one_mib,
                5 * one_mib,
                2 * one_mib,
                Duration::from_secs(3)
            ),
            Some(5)
        );
        // Huge sizes and durations never overflow or panic.
        assert_eq!(
            estimate_seconds_left(u64::MAX, u64::MAX, 0, Duration::from_secs(u64::MAX)),
            Some(u64::MAX)
        );
        assert_eq!(
            estimate_seconds_left(
                u64::MAX,
                u64::MAX,
                u64::MAX / 2,
                Duration::from_secs(u64::MAX)
            ),
            Some(u64::MAX - u64::MAX / 2)
        );
        assert_eq!(
            estimate_seconds_left(one_mib, u64::MAX, 0, Duration::from_secs(u64::MAX)),
            Some(u64::MAX)
        );
    }

    #[test]
    fn batch_len_never_mixes_kinds() {
        let make = |kind| PhoneFile {
            path: b"/s/0/f".to_vec(),
            size: 10,
            modified: 1,
            kind,
            relative: "Internal storage/f".into(),
        };
        let a = make(Kind::Photos);
        let b = make(Kind::Photos);
        let c = make(Kind::Videos);
        let refs = [&a, &b, &c];
        assert_eq!(batch_len(&refs), 2);
        assert_eq!(batch_len(&refs[2..]), 1);
        assert_eq!(batch_len(&[]), 0);
    }

    #[test]
    fn scan_kinds_returns_only_present_kinds_in_order() {
        let make = |kind, size| PhoneFile {
            path: b"/s/0/f".to_vec(),
            size,
            modified: 1,
            kind,
            relative: "Internal storage/f".into(),
        };
        let scan = Scan {
            files: vec![
                make(Kind::Other, 5),
                make(Kind::Photos, 10),
                make(Kind::Other, 7),
                make(Kind::Chats, 20),
            ],
            ..Scan::default()
        };
        assert_eq!(
            scan.kinds(),
            vec![
                KindTotal {
                    kind: Kind::Photos,
                    files: 1,
                    bytes: 10,
                },
                KindTotal {
                    kind: Kind::Chats,
                    files: 1,
                    bytes: 20,
                },
                KindTotal {
                    kind: Kind::Other,
                    files: 2,
                    bytes: 12,
                },
            ]
        );
    }

    #[test]
    fn report_deserializes_with_defaults_and_serializes_camel_case() {
        let report = Report {
            finished: true,
            found: 2,
            copied: 1,
            copied_bytes: 42,
            already_had: 1,
            kinds: vec![Kind::Photos],
            left_out: vec![KindTotal {
                kind: Kind::Videos,
                files: 3,
                bytes: 99,
            }],
            failed: vec![Problem {
                path: "/p".into(),
                reason: "no".into(),
            }],
            refused: vec![],
            skipped: vec![],
            personal: vec![],
            personal_left_out: vec![],
        };
        let val = serde_json::to_value(&report).unwrap();
        assert_eq!(val["copiedBytes"], 42);
        assert_eq!(val["alreadyHad"], 1);
        assert_eq!(val["kinds"], serde_json::json!(["photos"]));
        assert_eq!(val["leftOut"][0]["kind"], "videos");
        let parsed: Report =
            serde_json::from_str(r#"{"finished":true,"found":1,"copied":1}"#).unwrap();
        assert!(parsed.finished);
        assert!(parsed.kinds.is_empty());
        assert!(parsed.left_out.is_empty());
        assert!(parsed.personal.is_empty());
        assert!(parsed.personal_left_out.is_empty());
        assert_eq!(parsed.copied_bytes, 0);
        assert_eq!(parsed.already_had, 0);

        let progress = Progress {
            kind: Kind::Music,
            done_files: 1,
            total_files: 2,
            done_bytes: 50,
            total_bytes: 100,
            seconds_left: Some(3),
            personal: None,
        };
        let pval = serde_json::to_value(&progress).unwrap();
        assert_eq!(pval["kind"], "music");
        assert_eq!(pval["doneFiles"], 1);
        assert_eq!(pval["totalFiles"], 2);
        assert_eq!(pval["doneBytes"], 50);
        assert_eq!(pval["totalBytes"], 100);
        assert_eq!(pval["secondsLeft"], 3);
    }

    #[test]
    fn write_json_atomic_replaces_file_without_leaving_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("moota.json");
        let first = BackupInfo {
            format_version: FORMAT_VERSION,
            phone: Phone {
                serial: "ABC".into(),
                model: None,
            },
            backups: vec![],
        };
        write_json_atomic(&path, &first).unwrap();
        let second = BackupInfo {
            format_version: FORMAT_VERSION,
            phone: Phone {
                serial: "ABC".into(),
                model: Some("Pixel 9".into()),
            },
            backups: vec![BackupRecord {
                started: 100,
                ended: Some(200),
                finished: true,
                problems: 0,
            }],
        };
        write_json_atomic(&path, &second).unwrap();
        let read = read_info(dir.path()).unwrap().unwrap();
        assert_eq!(read, second);
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![OsStr::new("moota.json").to_os_string()]);
    }

    #[test]
    fn recognizes_only_our_json_temp_names() {
        assert!(is_our_json_temp_name(OsStr::new(".moota.json.123.0.tmp")));
        assert!(is_our_json_temp_name(OsStr::new(
            ".last-report.json.9999.42.tmp"
        )));
        assert!(!is_our_json_temp_name(OsStr::new(
            ".moota.json.123.0.tmp.bak"
        )));
        assert!(!is_our_json_temp_name(OsStr::new(
            ".moota.json.123.0.1.tmp"
        )));
        assert!(!is_our_json_temp_name(OsStr::new(".moota.json.123.tmp")));
        assert!(!is_our_json_temp_name(OsStr::new(".moota.json..0.tmp")));
        assert!(!is_our_json_temp_name(OsStr::new(".moota.json.123..tmp")));
        assert!(!is_our_json_temp_name(OsStr::new(".moota.json.abc.0.tmp")));
        assert!(!is_our_json_temp_name(OsStr::new(".moota.json.123.x.tmp")));
        assert!(!is_our_json_temp_name(OsStr::new("moota.json.123.0.tmp")));
        assert!(!is_our_json_temp_name(OsStr::new(
            ".catalog.jsonl.123.0.tmp"
        )));
    }

    #[test]
    fn backup_record_defaults_problems_for_older_moota_json() {
        let dir = tempfile::tempdir().unwrap();
        let old = r#"{"formatVersion":1,"phone":{"serial":"ABC","model":null},"backups":[{"started":1,"ended":2,"finished":true}]}"#;
        fs::write(dir.path().join("moota.json"), old).unwrap();
        let info = read_info(dir.path()).unwrap().unwrap();
        assert_eq!(info.backups[0].problems, 0);
    }

    #[test]
    fn keep_stops_before_moving_when_flag_is_set() {
        let dir = tempfile::tempdir().unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let server = Server::new("127.0.0.1:1".parse().unwrap()).with_stop(stop.clone());
        let mut job = Job::open(&server, "FAKE", dir.path()).unwrap();
        let file = PhoneFile {
            path: b"/storage/emulated/0/note.txt".to_vec(),
            size: 3,
            modified: 1_700_000_001,
            kind: Kind::Documents,
            relative: "Internal storage/note.txt".into(),
        };

        let (part, mut f) = job.parts.create().unwrap();
        f.write_all(b"one").unwrap();
        drop(f);
        stop.store(true, std::sync::atomic::Ordering::SeqCst);

        let err = job
            .keep(&Pending {
                file: &file,
                part: part.clone(),
                sha256: "a".repeat(64),
                size: 3,
                accounted: 3,
            })
            .unwrap_err();
        assert!(matches!(err.downcast_ref::<Error>(), Some(Error::Stopped)));
        assert!(part.exists());
        assert!(!dir.path().join("Files/Internal storage/note.txt").exists());
        assert!(read_catalog(&dir.path().join(CATALOG)).unwrap().is_empty());
    }

    #[test]
    fn free_space_uses_nearest_existing_parent() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("one").join("two").join("three");
        assert!(!nested.exists());
        let space = free_space(&nested).unwrap();
        assert!(space > 0);
        assert!(!dir.path().join("one").exists());
    }

    #[test]
    fn suggest_folder_reuses_own_skips_other_and_damaged_and_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("Moota");

        // Parent does not exist yet: returns <parent>/<safe model> and creates nothing.
        let safe = suggest_folder(&parent, "SER1", Some("Pixel:8?/Pro")).unwrap();
        assert_eq!(safe, parent.join("Pixel%3A8%3F Pro"));
        assert!(!parent.exists());

        // Missing model falls back to serial; reserved Windows name is escaped.
        let reserved = suggest_folder(&parent, "CON", None).unwrap();
        assert_eq!(reserved, parent.join("%43ON"));
        assert!(!parent.exists());

        fs::create_dir_all(&parent).unwrap();
        let write_owner = |name: &str, serial: &str| {
            let folder = parent.join(name);
            fs::create_dir_all(&folder).unwrap();
            let info = BackupInfo {
                format_version: FORMAT_VERSION,
                phone: Phone {
                    serial: serial.into(),
                    model: Some("Pixel 8".into()),
                },
                backups: vec![],
            };
            write_json_atomic(&folder.join(INFO_FILE), &info).unwrap();
            folder
        };

        // Another phone holds "Pixel 8", damaged json holds "Pixel 8 2", so "Pixel 8 3" is picked.
        write_owner("Pixel 8", "OTHER");
        let damaged = parent.join("Pixel 8 2");
        fs::create_dir_all(&damaged).unwrap();
        fs::write(damaged.join(INFO_FILE), b"{damaged").unwrap();
        let picked = suggest_folder(&parent, "MINE", Some("Pixel 8")).unwrap();
        assert_eq!(picked, parent.join("Pixel 8 3"));
        assert!(!picked.exists());

        // An existing folder for this phone wins even when an earlier slot is free.
        let mine = write_owner("Pixel 8 4", "MINE");
        assert_eq!(
            suggest_folder(&parent, "MINE", Some("Pixel 8")).unwrap(),
            mine
        );

        let clean = tempfile::tempdir().unwrap();
        let clean_parent = clean.path().join("Moota");
        let own = clean_parent.join("Pixel 8 2");
        fs::create_dir_all(&own).unwrap();
        let info = BackupInfo {
            format_version: FORMAT_VERSION,
            phone: Phone {
                serial: "MINE".into(),
                model: Some("Pixel 8".into()),
            },
            backups: vec![],
        };
        write_json_atomic(&own.join(INFO_FILE), &info).unwrap();
        assert_eq!(
            suggest_folder(&clean_parent, "MINE", Some("Pixel 8")).unwrap(),
            own
        );
        assert!(!clean_parent.join("Pixel 8").exists());

        // When parent is a file, fail promptly instead of looping.
        let file_parent = dir.path().join("not-a-folder");
        fs::write(&file_parent, b"file").unwrap();
        let err = suggest_folder(&file_parent, "MINE", Some("Pixel 8")).unwrap_err();
        assert!(format!("{err:#}").contains("not a folder"));
    }

    fn run_with_batch_time(
        server: &Server,
        phone: &Phone,
        scan: &Scan,
        kinds: &[Kind],
        folder: &Path,
        batch_time: Duration,
        progress: &mut dyn FnMut(&Progress),
    ) -> Result<Report> {
        fs::create_dir_all(folder)?;
        let folder = fs::canonicalize(folder)?;
        let mut selected: Vec<&PhoneFile> = scan
            .files
            .iter()
            .filter(|f| kinds.contains(&f.kind))
            .collect();
        selected.sort_by_key(|f| f.kind);
        let mut report = Report {
            found: selected.len(),
            kinds: kinds.to_vec(),
            refused: scan.refused.clone(),
            skipped: scan.skipped.clone(),
            ..Report::default()
        };
        let mut job = Job::open(server, &phone.serial, &folder)?;
        job.batch_time = batch_time;
        let res = job.copy_all(&selected, kinds, &mut report, progress);
        drop(job);
        report.finished = res.is_ok();
        res.map(|()| report)
    }

    #[test]
    fn batch_time_zero_copies_multiple_kinds_once_each_and_cleans_unfinished() {
        let phone = fake_phone::FakePhone::start();
        let entries: &[(&[u8], &[u8])] = &[
            (b"/storage/emulated/0/p1.jpg", b"photo-one"),
            (b"/storage/emulated/0/p2.jpg", b"photo-two"),
            (b"/storage/emulated/0/p3.jpg", b"photo-three"),
            (b"/storage/emulated/0/d1.pdf", b"doc-one"),
            (b"/storage/emulated/0/d2.txt", b"doc-two"),
        ];
        for (i, &(path, data)) in entries.iter().enumerate() {
            phone.put(path, data, 1_700_000_001 + i as u64);
        }
        let server = Server::new(phone.addr());
        let dev = Phone {
            serial: phone.serial().into(),
            model: Some(phone.model().into()),
        };
        let scan = scan(&server, &dev.serial).unwrap();
        let dest = tempfile::tempdir().unwrap();

        let report = run_with_batch_time(
            &server,
            &dev,
            &scan,
            &Kind::ALL,
            dest.path(),
            Duration::ZERO,
            &mut |_| {},
        )
        .unwrap();

        assert!(report.finished);
        assert_eq!(report.copied, entries.len());
        assert_eq!(phone.recv_log().len(), entries.len());
        let mut seen = HashSet::new();
        for p in phone.recv_log() {
            assert!(seen.insert(p), "file fetched more than once");
        }
        for &(path, data) in entries {
            let name = std::str::from_utf8(path)
                .unwrap()
                .strip_prefix("/storage/emulated/0/")
                .unwrap();
            let saved = dest
                .path()
                .join("Files")
                .join("Internal storage")
                .join(name);
            assert_eq!(fs::read(saved).unwrap(), data);
        }
        let unfinished = dest.path().join("Unfinished");
        assert!(!unfinished.exists() || fs::read_dir(&unfinished).unwrap().next().is_none());
    }

    #[test]
    fn batch_time_zero_keeps_earlier_files_when_phone_drops_on_third() {
        let phone = fake_phone::FakePhone::start();
        let third_data = vec![b'3'; 200_000];
        phone.put(b"/storage/emulated/0/f1.jpg", b"one", 1_700_000_001);
        phone.put(b"/storage/emulated/0/f2.jpg", b"two", 1_700_000_002);
        phone.put(b"/storage/emulated/0/f3.jpg", &third_data, 1_700_000_003);
        phone.put(b"/storage/emulated/0/f4.jpg", b"four", 1_700_000_004);
        phone.set_drop_halfway(Some(b"/storage/emulated/0/f3.jpg"));

        let server = Server::new(phone.addr());
        let dev = Phone {
            serial: phone.serial().into(),
            model: Some(phone.model().into()),
        };
        let scan_res = scan(&server, &dev.serial).unwrap();
        let dest = tempfile::tempdir().unwrap();

        let err = run_with_batch_time(
            &server,
            &dev,
            &scan_res,
            &Kind::ALL,
            dest.path(),
            Duration::ZERO,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(matches!(err.downcast_ref::<Error>(), Some(Error::Lost(_))));

        let files_dir = dest.path().join("Files").join("Internal storage");
        assert_eq!(fs::read(files_dir.join("f1.jpg")).unwrap(), b"one");
        assert_eq!(fs::read(files_dir.join("f2.jpg")).unwrap(), b"two");
        assert!(!files_dir.join("f3.jpg").exists());
        assert!(!files_dir.join("f4.jpg").exists());
        let known = read_catalog(&dest.path().join(CATALOG)).unwrap();
        assert_eq!(known.len(), 2);
        assert!(known.contains_key("/storage/emulated/0/f1.jpg"));
        assert!(known.contains_key("/storage/emulated/0/f2.jpg"));

        phone.set_drop_halfway(None);
        phone.clear_recv_log();
        let resumed = run_with_batch_time(
            &server,
            &dev,
            &scan_res,
            &Kind::ALL,
            dest.path(),
            Duration::ZERO,
            &mut |_| {},
        )
        .unwrap();
        assert!(resumed.finished);
        assert_eq!(resumed.already_had, 2);
        assert_eq!(resumed.copied, 2);
        assert_eq!(
            phone.recv_log(),
            vec![
                b"/storage/emulated/0/f3.jpg".to_vec(),
                b"/storage/emulated/0/f4.jpg".to_vec(),
            ]
        );
        assert_eq!(fs::read(files_dir.join("f3.jpg")).unwrap(), third_data);
        assert_eq!(fs::read(files_dir.join("f4.jpg")).unwrap(), b"four");
    }

    #[test]
    fn long_batch_time_keeps_no_file_when_phone_drops_on_third() {
        let phone = fake_phone::FakePhone::start();
        let third_data = vec![b'3'; 200_000];
        phone.put(b"/storage/emulated/0/f1.jpg", b"one", 1_700_000_001);
        phone.put(b"/storage/emulated/0/f2.jpg", b"two", 1_700_000_002);
        phone.put(b"/storage/emulated/0/f3.jpg", &third_data, 1_700_000_003);
        phone.put(b"/storage/emulated/0/f4.jpg", b"four", 1_700_000_004);
        phone.set_drop_halfway(Some(b"/storage/emulated/0/f3.jpg"));

        let server = Server::new(phone.addr());
        let dev = Phone {
            serial: phone.serial().into(),
            model: Some(phone.model().into()),
        };
        let scan_res = scan(&server, &dev.serial).unwrap();
        let dest = tempfile::tempdir().unwrap();

        let err = run_with_batch_time(
            &server,
            &dev,
            &scan_res,
            &Kind::ALL,
            dest.path(),
            Duration::from_secs(3600),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(matches!(err.downcast_ref::<Error>(), Some(Error::Lost(_))));

        assert!(!dest.path().join("Files").exists());
        assert!(read_catalog(&dest.path().join(CATALOG)).unwrap().is_empty());
    }

    #[test]
    fn batch_time_zero_retries_corrupt_once_and_reports_always_corrupt_once() {
        let phone = fake_phone::FakePhone::start();
        phone.put(b"/storage/emulated/0/a.jpg", b"alpha", 1_700_000_001);
        phone.put(b"/storage/emulated/0/b.jpg", b"beta", 1_700_000_002);
        phone.put(b"/storage/emulated/0/c.jpg", b"gamma", 1_700_000_003);
        phone.put(b"/storage/emulated/0/d.jpg", b"delta", 1_700_000_004);
        phone.set_corrupt_once(b"/storage/emulated/0/a.jpg");
        phone.set_corrupt_always(b"/storage/emulated/0/b.jpg");

        let server = Server::new(phone.addr());
        let dev = Phone {
            serial: phone.serial().into(),
            model: Some(phone.model().into()),
        };
        let scan_res = scan(&server, &dev.serial).unwrap();
        let dest = tempfile::tempdir().unwrap();

        let report = run_with_batch_time(
            &server,
            &dev,
            &scan_res,
            &Kind::ALL,
            dest.path(),
            Duration::ZERO,
            &mut |_| {},
        )
        .unwrap();

        assert!(report.finished);
        assert_eq!(report.copied, 3);
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].path, "/storage/emulated/0/b.jpg");
        let files_dir = dest.path().join("Files").join("Internal storage");
        assert_eq!(fs::read(files_dir.join("a.jpg")).unwrap(), b"alpha");
        assert!(!files_dir.join("b.jpg").exists());
        assert_eq!(fs::read(files_dir.join("c.jpg")).unwrap(), b"gamma");
        assert_eq!(fs::read(files_dir.join("d.jpg")).unwrap(), b"delta");
    }

    #[test]
    fn batch_time_zero_refused_first_file_does_not_loop_or_skip_next() {
        let phone = fake_phone::FakePhone::start();
        phone.put(b"/storage/emulated/0/first.jpg", b"1", 1_700_000_001);
        phone.put(b"/storage/emulated/0/second.jpg", b"2", 1_700_000_002);
        phone.put(b"/storage/emulated/0/third.jpg", b"3", 1_700_000_003);
        phone.refuse_recv(b"/storage/emulated/0/first.jpg", "Permission denied");

        let server = Server::new(phone.addr());
        let dev = Phone {
            serial: phone.serial().into(),
            model: Some(phone.model().into()),
        };
        let scan_res = scan(&server, &dev.serial).unwrap();
        let dest = tempfile::tempdir().unwrap();

        let report = run_with_batch_time(
            &server,
            &dev,
            &scan_res,
            &Kind::ALL,
            dest.path(),
            Duration::ZERO,
            &mut |_| {},
        )
        .unwrap();

        assert!(report.finished);
        assert_eq!(report.copied, 2);
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].path, "/storage/emulated/0/first.jpg");
        let files_dir = dest.path().join("Files").join("Internal storage");
        assert!(!files_dir.join("first.jpg").exists());
        assert_eq!(fs::read(files_dir.join("second.jpg")).unwrap(), b"2");
        assert_eq!(fs::read(files_dir.join("third.jpg")).unwrap(), b"3");
        assert_eq!(
            phone.recv_log(),
            vec![
                b"/storage/emulated/0/first.jpg".to_vec(),
                b"/storage/emulated/0/second.jpg".to_vec(),
                b"/storage/emulated/0/third.jpg".to_vec(),
            ]
        );
    }

    #[test]
    fn progress_done_files_rises_during_run_and_never_falls() {
        let phone = fake_phone::FakePhone::start();
        phone.put(b"/storage/emulated/0/f1.jpg", b"one", 1_700_000_001);
        phone.put(b"/storage/emulated/0/f2.jpg", b"two", 1_700_000_002);
        phone.put(b"/storage/emulated/0/f3.jpg", b"three", 1_700_000_003);
        phone.put(b"/storage/emulated/0/f4.jpg", b"four", 1_700_000_004);

        let server = Server::new(phone.addr());
        let dev = Phone {
            serial: phone.serial().into(),
            model: Some(phone.model().into()),
        };
        let scan_res = scan(&server, &dev.serial).unwrap();
        let dest = tempfile::tempdir().unwrap();

        let mut counts = Vec::new();
        let report = run_with_batch_time(
            &server,
            &dev,
            &scan_res,
            &Kind::ALL,
            dest.path(),
            Duration::ZERO,
            &mut |p| counts.push(p.done_files),
        )
        .unwrap();
        assert!(report.finished);
        assert_eq!(counts.first().copied(), Some(0));
        assert_eq!(counts.last().copied(), Some(4));
        for pair in counts.windows(2) {
            assert!(pair[0] <= pair[1], "done_files went backwards: {counts:?}");
        }
        assert!(counts.contains(&1), "expected 1 in {counts:?}");
        assert!(counts.contains(&2), "expected 2 in {counts:?}");
        assert!(counts.contains(&3), "expected 3 in {counts:?}");
    }
}

#[cfg(all(test, unix))]
mod listing_command_tests {
    use super::*;
    use std::collections::HashSet;
    use std::ffi::OsString;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Output};

    fn write_tool(bin: &Path, name: &str, body: &str) {
        let path = bin.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
    }

    fn write_stat(bin: &Path, log: Option<&Path>, extra: &str) {
        let mut body = String::from("shift 2\n");
        if let Some(log) = log {
            let quoted = String::from_utf8(quote(log.as_os_str().as_bytes())).unwrap();
            body.push_str(&format!("printf 'batch\\n' >> {quoted}\n"));
        }
        body.push_str("for f in \"$@\"; do\n  printf '//3/17/%s\\n' \"$f\"\ndone\n");
        body.push_str(extra);
        write_tool(bin, "stat", &body);
    }

    fn run_listing(root: &Path, bin: &Path) -> Output {
        let old_path = std::env::var_os("PATH").unwrap_or_default();
        let path_env = std::env::join_paths(
            std::iter::once(bin.to_path_buf()).chain(std::env::split_paths(&old_path)),
        )
        .unwrap();
        let cmd = OsString::from_vec(listing_command(root.as_os_str().as_bytes()));
        Command::new("/bin/sh")
            .arg("-c")
            .arg(cmd)
            .env("PATH", path_env)
            .output()
            .unwrap()
    }

    fn parsed_paths(stdout: &[u8], root: &Path) -> Vec<Vec<u8>> {
        let root = Root {
            path: root.as_os_str().as_bytes().to_vec(),
            label: "Internal storage".into(),
        };
        let mut files = Vec::new();
        parse_listing(stdout, &root, &mut files).unwrap();
        for file in &files {
            assert_eq!((file.size, file.modified), (3, 17));
        }
        files.into_iter().map(|f| f.path).collect()
    }

    #[test]
    fn handles_awkward_names_and_root_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("dir's name");
        let bin = tempfile::tempdir().unwrap();
        fs::create_dir_all(&root).unwrap();
        write_stat(bin.path(), None, "");

        let names = [
            "line1\nline2.txt",
            "it's \"quoted\".txt",
            "with space.txt",
            "-dash.txt",
            "$HOME.txt",
            "back\\slash.txt",
        ];
        let mut expected = HashSet::new();
        for name in names {
            let path = root.join(name);
            fs::write(&path, b"abc").unwrap();
            expected.insert(path.as_os_str().as_bytes().to_vec());
        }

        let out = run_listing(&root, bin.path());
        assert_eq!(out.status.code(), Some(0));
        assert!(out.stderr.is_empty());
        let got = parsed_paths(&out.stdout, &root);
        assert_eq!(got.len(), expected.len());
        let got_set: HashSet<Vec<u8>> = got.into_iter().collect();
        assert_eq!(got_set, expected);
    }

    #[test]
    fn splits_many_long_names_into_multiple_batches() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let log_dir = tempfile::tempdir().unwrap();
        let log = log_dir.path().join("batches.log");
        write_stat(bin.path(), Some(&log), "");

        let pad = "a".repeat(80);
        let mut expected = HashSet::new();
        for i in 0..3_000 {
            let path = tmp.path().join(format!("long_name_{i:04}_{pad}.txt"));
            fs::write(&path, b"abc").unwrap();
            expected.insert(path.as_os_str().as_bytes().to_vec());
        }

        let out = run_listing(tmp.path(), bin.path());
        assert_eq!(out.status.code(), Some(0));
        assert!(out.stderr.is_empty());
        let batches = fs::read_to_string(&log).unwrap().lines().count();
        assert!(batches > 1, "expected multiple batches, got {batches}");
        let got = parsed_paths(&out.stdout, tmp.path());
        assert_eq!(got.len(), expected.len());
        let got_set: HashSet<Vec<u8>> = got.into_iter().collect();
        assert_eq!(got_set, expected);
    }

    #[test]
    fn handles_empty_and_missing_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let log = bin.path().join("stat.log");
        write_stat(bin.path(), Some(&log), "");

        let empty = run_listing(tmp.path(), bin.path());
        assert_eq!(empty.status.code(), Some(0));
        assert!(empty.stdout.is_empty());
        assert!(empty.stderr.is_empty());
        assert!(!log.exists(), "stat must not run for an empty folder");

        let missing = run_listing(&tmp.path().join("does-not-exist"), bin.path());
        assert_eq!(missing.status.code(), Some(1));
        assert!(missing.stdout.is_empty());
        assert!(!missing.stderr.is_empty());
        assert!(!log.exists());
    }

    #[test]
    fn stat_status_one_keeps_records_and_complaint() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let file = tmp.path().join("one.txt");
        fs::write(&file, b"abc").unwrap();
        write_stat(bin.path(), None, "printf 'stat: refused\\n' >&2\nexit 1");

        let out = run_listing(tmp.path(), bin.path());
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(String::from_utf8_lossy(&out.stderr), "stat: refused\n");
        assert_eq!(
            parsed_paths(&out.stdout, tmp.path()),
            vec![file.as_os_str().as_bytes().to_vec()]
        );
    }

    #[test]
    fn killed_stat_reports_status_above_one() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("one.txt"), b"abc").unwrap();
        write_stat(bin.path(), None, "kill -9 $$");

        let out = run_listing(tmp.path(), bin.path());
        assert!(
            matches!(out.status.code(), Some(code) if code > 1),
            "status: {:?}",
            out.status
        );
    }

    #[test]
    fn failing_find_reports_status_above_one() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        write_stat(bin.path(), None, "");

        for ending in ["kill -9 $$", "exit 3"] {
            write_tool(
                bin.path(),
                "find",
                &format!("printf '%s\\0' '/fake/one'\n{ending}"),
            );
            let out = run_listing(tmp.path(), bin.path());
            assert!(
                matches!(out.status.code(), Some(code) if code > 1),
                "ending {ending} gave status {:?}",
                out.status
            );
            assert_eq!(out.stdout, b"//3/17//fake/one\n");
        }
    }

    #[test]
    fn failing_xargs_reports_status_above_one() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("one.txt"), b"abc").unwrap();
        write_stat(bin.path(), None, "");

        for ending in ["exit 1", "kill -9 $$", "exit 127"] {
            write_tool(bin.path(), "xargs", &format!("cat >/dev/null\n{ending}"));
            let out = run_listing(tmp.path(), bin.path());
            assert!(
                matches!(out.status.code(), Some(code) if code > 1),
                "ending {ending} gave status {:?}",
                out.status
            );
            assert!(out.stdout.is_empty());
        }
    }

    fn assert_catalog_points_to_checked_bytes(folder: &Path) {
        for entry in read_catalog(&folder.join(CATALOG)).unwrap().values() {
            let mut path = folder.join("Files");
            path.extend(entry.local.split('/'));
            let bytes = fs::read(path).unwrap();
            assert_eq!(bytes.len() as u64, entry.size);
            assert_eq!(format!("{:x}", Sha256::digest(&bytes)), entry.sha256);
        }
    }

    fn back_up_fake(phone: &fake_phone::FakePhone, folder: &Path) -> Report {
        let server = Server::new(phone.addr());
        let dev = Phone {
            serial: phone.serial().into(),
            model: Some(phone.model().into()),
        };
        let current = scan(&server, &dev.serial).unwrap();
        run(
            &server,
            &dev,
            &current,
            &Kind::ALL,
            &[],
            folder,
            &mut |_| {},
        )
        .unwrap()
    }

    fn merge_fake_duplicates(folder: &Path) {
        let found = crate::duplicates::find(folder, &|| false, |_, _| {}).unwrap();
        let group = found.groups.iter().find(|g| g.copies.len() == 2).unwrap();
        let remove = group.copies.iter().find(|c| c.id != group.keep).unwrap();
        crate::duplicates::remove(
            folder,
            &[crate::duplicates::Choice {
                group_id: group.id.clone(),
                keep: group.keep.clone(),
                remove: vec![remove.id.clone()],
            }],
            &|| false,
        )
        .unwrap();
    }

    #[test]
    fn shared_local_changes_copy_new_bytes_without_changing_the_other_path() {
        let phone = fake_phone::FakePhone::start();
        let a = b"/storage/emulated/0/DCIM/a.jpg";
        let b = b"/storage/emulated/0/Pictures/b.jpg";
        phone.put(a, b"same", 10);
        phone.put(b, b"same", 10);
        let folder = tempfile::tempdir().unwrap();
        back_up_fake(&phone, folder.path());
        merge_fake_duplicates(folder.path());

        phone.put(b, b"next", 11);
        back_up_fake(&phone, folder.path());
        let entries = read_catalog(&folder.path().join(CATALOG)).unwrap();
        let a_entry = entries.get(&catalog_key(a)).unwrap();
        let b_entry = entries.get(&catalog_key(b)).unwrap();
        let mut a_path = folder.path().join("Files");
        a_path.extend(a_entry.local.split('/'));
        let mut b_path = folder.path().join("Files");
        b_path.extend(b_entry.local.split('/'));
        assert_eq!(fs::read(a_path).unwrap(), b"same");
        assert_eq!(fs::read(b_path).unwrap(), b"next");

        phone.put(b, b"last", 12);
        back_up_fake(&phone, folder.path());
        assert_catalog_points_to_checked_bytes(folder.path());
    }

    #[test]
    fn original_shared_path_can_change_without_changing_the_duplicate_path() {
        let phone = fake_phone::FakePhone::start();
        let a = b"/storage/emulated/0/DCIM/a.jpg";
        let b = b"/storage/emulated/0/Pictures/b.jpg";
        phone.put(a, b"same", 10);
        phone.put(b, b"same", 10);
        let folder = tempfile::tempdir().unwrap();
        back_up_fake(&phone, folder.path());
        merge_fake_duplicates(folder.path());
        phone.put(a, b"edit", 11);
        back_up_fake(&phone, folder.path());
        let entries = read_catalog(&folder.path().join(CATALOG)).unwrap();
        let original = entries.get(&catalog_key(a)).unwrap();
        let duplicate = entries.get(&catalog_key(b)).unwrap();
        let mut original_path = folder.path().join("Files");
        original_path.extend(original.local.split('/'));
        let mut duplicate_path = folder.path().join("Files");
        duplicate_path.extend(duplicate.local.split('/'));
        assert_eq!(fs::read(original_path).unwrap(), b"edit");
        assert_eq!(fs::read(duplicate_path).unwrap(), b"same");
        assert_catalog_points_to_checked_bytes(folder.path());
    }

    #[test]
    fn both_shared_paths_changing_and_deleted_shared_copy_are_recopied_safely() {
        let phone = fake_phone::FakePhone::start();
        let a = b"/storage/emulated/0/DCIM/a.jpg";
        let b = b"/storage/emulated/0/Pictures/b.jpg";
        phone.put(a, b"same", 10);
        phone.put(b, b"same", 10);
        let folder = tempfile::tempdir().unwrap();
        back_up_fake(&phone, folder.path());
        merge_fake_duplicates(folder.path());
        phone.put(a, b"one!", 11);
        phone.put(b, b"two!", 11);
        back_up_fake(&phone, folder.path());
        assert_catalog_points_to_checked_bytes(folder.path());

        phone.put(a, b"same", 12);
        phone.put(b, b"same", 12);
        back_up_fake(&phone, folder.path());
        merge_fake_duplicates(folder.path());
        let shared = read_catalog(&folder.path().join(CATALOG)).unwrap()[&catalog_key(a)]
            .local
            .clone();
        let mut shared_path = folder.path().join("Files");
        shared_path.extend(shared.split('/'));
        fs::remove_file(shared_path).unwrap();
        let report = back_up_fake(&phone, folder.path());
        assert_eq!(report.copied, 2);
        assert_catalog_points_to_checked_bytes(folder.path());
    }

    #[test]
    fn backup_run_clears_whatsapp_leftovers_and_keeps_unrelated_entries() {
        let phone = fake_phone::FakePhone::start();
        phone.put(b"/storage/emulated/0/a.jpg", b"photo", 1_700_000_001);
        let folder = tempfile::tempdir().unwrap();
        let unfinished = folder.path().join("Unfinished");
        fs::create_dir(&unfinished).unwrap();
        for name in [
            "whatsapp-1.db",
            "whatsapp-1.db-wal",
            "whatsapp-1.db-shm",
            "whatsapp-1.db-journal",
        ] {
            fs::write(unfinished.join(name), b"leftover").unwrap();
        }
        fs::create_dir(unfinished.join("whatsapp-export-2")).unwrap();
        fs::write(unfinished.join("whatsapp-export-2/index.html"), b"half").unwrap();
        fs::write(unfinished.join("whatsapp-notes.db"), b"keep").unwrap();
        fs::write(unfinished.join("whatsapp-export-2x"), b"keep").unwrap();
        #[cfg(unix)]
        {
            let target = folder.path().join("keep-target");
            fs::write(&target, b"target").unwrap();
            std::os::unix::fs::symlink(&target, unfinished.join("whatsapp-5.db")).unwrap();
        }

        let report = back_up_fake(&phone, folder.path());
        assert!(report.finished);
        assert_eq!(report.copied, 1);
        for name in [
            "whatsapp-1.db",
            "whatsapp-1.db-wal",
            "whatsapp-1.db-shm",
            "whatsapp-1.db-journal",
            "whatsapp-export-2",
        ] {
            assert!(!unfinished.join(name).exists(), "{name} should be removed");
        }
        assert_eq!(
            fs::read(unfinished.join("whatsapp-notes.db")).unwrap(),
            b"keep"
        );
        assert_eq!(
            fs::read(unfinished.join("whatsapp-export-2x")).unwrap(),
            b"keep"
        );
        #[cfg(unix)]
        {
            assert!(fs::symlink_metadata(unfinished.join("whatsapp-5.db")).is_ok());
            assert_eq!(
                fs::read(folder.path().join("keep-target")).unwrap(),
                b"target"
            );
        }
        assert_eq!(
            fs::read(folder.path().join("Files/Internal storage/a.jpg")).unwrap(),
            b"photo"
        );
    }

    #[test]
    fn backup_run_works_normally_without_leftovers() {
        let phone = fake_phone::FakePhone::start();
        phone.put(b"/storage/emulated/0/a.jpg", b"photo", 1_700_000_001);
        let folder = tempfile::tempdir().unwrap();
        let report = back_up_fake(&phone, folder.path());
        assert!(report.finished);
        assert_eq!(report.copied, 1);
        assert!(!folder.path().join("Unfinished").exists());
        assert_eq!(
            fs::read(folder.path().join("Files/Internal storage/a.jpg")).unwrap(),
            b"photo"
        );
    }

    #[test]
    fn backup_run_removes_unfinished_when_only_whatsapp_leftovers_existed() {
        let phone = fake_phone::FakePhone::start();
        let folder = tempfile::tempdir().unwrap();
        let unfinished = folder.path().join("Unfinished");
        fs::create_dir(&unfinished).unwrap();
        fs::write(unfinished.join("whatsapp-1.db"), b"leftover").unwrap();
        fs::create_dir(unfinished.join("whatsapp-export-1")).unwrap();

        let server = Server::new(phone.addr());
        let dev = Phone {
            serial: phone.serial().into(),
            model: Some(phone.model().into()),
        };
        let current = scan(&server, &dev.serial).unwrap();
        let report = run(
            &server,
            &dev,
            &current,
            &[],
            &[PersonalKind::Contacts],
            folder.path(),
            &mut |_| {},
        )
        .unwrap();
        assert!(report.finished);
        assert!(!unfinished.exists());
    }

    #[test]
    fn backup_run_fails_when_whatsapp_leftover_cannot_be_removed() {
        use std::os::unix::fs::PermissionsExt;
        struct RestoreMode(PathBuf);
        impl Drop for RestoreMode {
            fn drop(&mut self) {
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
            }
        }
        let phone = fake_phone::FakePhone::start();
        phone.put(b"/storage/emulated/0/a.jpg", b"photo", 1_700_000_001);
        let folder = tempfile::tempdir().unwrap();
        let unfinished = folder.path().join("Unfinished");
        fs::create_dir(&unfinished).unwrap();
        fs::write(unfinished.join("whatsapp-1.db"), b"leftover").unwrap();
        fs::set_permissions(&unfinished, fs::Permissions::from_mode(0o555)).unwrap();
        let _restore = RestoreMode(unfinished.clone());

        let server = Server::new(phone.addr());
        let dev = Phone {
            serial: phone.serial().into(),
            model: Some(phone.model().into()),
        };
        let current = scan(&server, &dev.serial).unwrap();
        let error = run(
            &server,
            &dev,
            &current,
            &Kind::ALL,
            &[],
            folder.path(),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("Could not remove an unfinished WhatsApp file."));
        assert!(!format!("{error:#}").contains("whatsapp-1.db"));
        assert!(!folder.path().join(INFO_FILE).exists());
        assert!(!folder.path().join("Files").exists());
    }
}
