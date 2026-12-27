//! Lists the phone's shared storage, copies it, and checks every copy against the phone.

use crate::adb::{quote, Error, Server, Sync, MAX_COMMAND, MAX_PATH};
use crate::names::{as_text, local_path, Taken};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const BATCH_FILES: usize = 200;
const BATCH_BYTES: u64 = 256 * 1024 * 1024;
const SPACE_MARGIN: u64 = 512 * 1024 * 1024;
const CATALOG: &str = "catalog.jsonl";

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
    /// Path inside the backup's Files folder, before safe names are applied.
    relative: String,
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
}

/// One finished, checked copy. The catalog holds one of these per line.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    phone: String,
    local: String,
    size: u64,
    modified: i64,
    sha256: String,
}

#[derive(Debug, Serialize)]
pub struct Problem {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Default, Serialize)]
pub struct Report {
    pub finished: bool,
    pub found: usize,
    pub copied: usize,
    pub copied_bytes: u64,
    pub already_had: usize,
    pub failed: Vec<Problem>,
    pub refused: Vec<String>,
    pub skipped: Vec<String>,
}

pub struct Progress {
    pub done_files: usize,
    pub total_files: usize,
    pub done_bytes: u64,
    pub total_bytes: u64,
}

pub fn scan(server: &Server, serial: &str) -> Result<Scan> {
    let mut scan = Scan {
        roots: find_roots(server, serial)?,
        ..Scan::default()
    };
    for (index, root) in scan.roots.iter().enumerate() {
        let is_sd = index > 0;
        let mut command = b"find ".to_vec();
        command.extend(quote(&root.path));
        // No path from find contains "//", so it marks the start of each record safely,
        // even if a file name holds a line break.
        command.extend(b" -type f -exec stat -c '//%s/%Y/%n' {} +");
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
    Some(PhoneFile {
        path,
        size,
        modified,
        relative,
    })
}

/// Copies everything in `scan` into `folder`. Files already copied and unchanged are left alone.
/// The report is saved in the folder whether or not the copy reaches the end.
pub fn run(
    server: &Server,
    serial: &str,
    scan: &Scan,
    folder: &Path,
    progress: &mut dyn FnMut(&Progress),
) -> Result<Report> {
    fs::create_dir_all(folder).with_context(|| format!("could not create {}", folder.display()))?;
    // On Windows this also lifts the 260-character limit on paths.
    let folder = fs::canonicalize(folder)?;
    let _lock = FolderLock::take(&folder)?;
    let mut report = Report {
        found: scan.files.len(),
        refused: scan.refused.clone(),
        skipped: scan.skipped.clone(),
        ..Report::default()
    };
    let mut job = Job::open(server, serial, &folder)?;
    let result = job.copy_all(scan, &mut report, progress);
    drop(job);
    report.finished = result.is_ok();
    let written = serde_json::to_vec_pretty(&report)?;
    fs::write(folder.join("last-report.json"), written).context("could not save the report")?;
    result.map(|()| report)
}

/// Unlocks explicitly on drop so a descriptor briefly inherited by a child process
/// cannot keep the backup folder locked after this run ends.
struct FolderLock(File);

impl FolderLock {
    fn take(folder: &Path) -> Result<Self> {
        let file = File::create(folder.join("in-use.lock"))
            .with_context(|| format!("could not lock {}", folder.display()))?;
        match fs4::fs_std::FileExt::try_lock_exclusive(&file) {
            Ok(true) => Ok(FolderLock(file)),
            Ok(false) => bail!("another backup is already writing to {}", folder.display()),
            Err(e) => Err(e).with_context(|| format!("could not lock {}", folder.display())),
        }
    }
}

impl Drop for FolderLock {
    fn drop(&mut self) {
        let _ = fs4::fs_std::FileExt::unlock(&self.0);
    }
}

struct Job<'a> {
    server: &'a Server,
    serial: &'a str,
    folder: &'a Path,
    known: HashMap<String, Entry>,
    taken: Taken,
    catalog: File,
    sync: Option<Sync>,
    stamp: String,
    owned_parts: HashSet<PathBuf>,
    next_part: u64,
}

impl Drop for Job<'_> {
    fn drop(&mut self) {
        self.clean_unfinished();
    }
}

struct Pending<'a> {
    file: &'a PhoneFile,
    part: PathBuf,
    sha256: String,
    size: u64,
}

impl<'a> Job<'a> {
    fn open(server: &'a Server, serial: &'a str, folder: &'a Path) -> Result<Self> {
        let known = read_catalog(&folder.join(CATALOG))?;
        let mut taken = Taken::default();
        for entry in known.values() {
            taken.add(&entry.local);
        }
        let mut catalog = OpenOptions::new()
            .create(true)
            .append(true)
            .open(folder.join(CATALOG))?;
        // Ends a line that a crash may have cut short, so the next entry starts clean.
        catalog.write_all(b"\n")?;
        let unfinished = folder.join("Unfinished");
        fs::create_dir_all(&unfinished)?;
        remove_leftover_parts(&unfinished)?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_secs()
            .to_string();
        Ok(Job {
            server,
            serial,
            folder,
            known,
            taken,
            catalog,
            sync: None,
            stamp,
            owned_parts: HashSet::new(),
            next_part: 0,
        })
    }

    fn copy_all(
        &mut self,
        scan: &Scan,
        report: &mut Report,
        progress: &mut dyn FnMut(&Progress),
    ) -> Result<()> {
        let todo: Vec<&PhoneFile> = scan.files.iter().filter(|f| !self.is_copied(f)).collect();
        report.already_had = scan.files.len() - todo.len();
        let total_bytes: u64 = todo.iter().map(|f| f.size).sum();
        let free = fs4::available_space(self.folder)?;
        if total_bytes.saturating_add(SPACE_MARGIN) > free {
            bail!(
                "not enough space: the backup needs {} and {} is free",
                human(total_bytes + SPACE_MARGIN),
                human(free)
            );
        }

        let mut state = Progress {
            done_files: 0,
            total_files: todo.len(),
            done_bytes: 0,
            total_bytes,
        };
        let mut rest = todo.as_slice();
        while !rest.is_empty() {
            let (batch, later) = rest.split_at(batch_len(rest));
            rest = later;
            let mut again = self.copy_batch(batch, report, &mut state, progress, true)?;
            if !again.is_empty() {
                // A file can change while it is being read. One more try settles most of these.
                again = self.copy_batch(&again, report, &mut state, progress, false)?;
                debug_assert!(again.is_empty());
            }
            state.done_files += batch.len();
            progress(&state);
        }
        self.clean_unfinished();
        Ok(())
    }

    fn is_copied(&self, file: &PhoneFile) -> bool {
        self.known.get(&catalog_key(&file.path)).is_some_and(|e| {
            e.size == file.size
                && e.modified == file.modified
                && fs::metadata(self.files_path(&e.local))
                    .is_ok_and(|m| m.is_file() && m.len() == e.size)
        })
    }

    fn files_path(&self, local: &str) -> PathBuf {
        let mut path = self.folder.join("Files");
        path.extend(local.split('/'));
        path
    }

    /// Copies a batch, then asks the phone for checksums. Returns the files worth another try.
    fn copy_batch<'f>(
        &mut self,
        batch: &[&'f PhoneFile],
        report: &mut Report,
        state: &mut Progress,
        progress: &mut dyn FnMut(&Progress),
        may_retry: bool,
    ) -> Result<Vec<&'f PhoneFile>> {
        let mut pending = Vec::new();
        for &file in batch {
            if file.path.len() > MAX_PATH {
                report.failed.push(Problem {
                    path: as_text(&file.path),
                    reason: format!(
                        "its path is too long for adb to send ({} bytes, the limit is {MAX_PATH})",
                        file.path.len()
                    ),
                });
                continue;
            }
            let (part, out) = self.create_part()?;
            match self.fetch(file, out, state, progress, may_retry) {
                Ok((sha256, size)) => pending.push(Pending {
                    file,
                    part,
                    sha256,
                    size,
                }),
                Err(Error::Refused(reason)) => {
                    self.sync = None;
                    let _ = self.delete_part(&part);
                    report.failed.push(Problem {
                        path: as_text(&file.path),
                        reason,
                    });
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
                    }
                    Err(err) if is_local_path_too_long(&err) => {
                        let _ = self.delete_part(&item.part);
                        report.failed.push(Problem {
                            path: as_text(&item.file.path),
                            reason: "its path is too long to save on this computer; a backup folder with a shorter path may help".into(),
                        });
                    }
                    Err(err) => return Err(err),
                }
            } else {
                self.delete_part(&item.part)?;
                if may_retry {
                    again.push(item.file);
                } else {
                    let reason = match sum {
                        Some(_) => "it kept changing while it was being copied",
                        None => "the phone could not read it back for checking",
                    };
                    report.failed.push(Problem {
                        path: as_text(&item.file.path),
                        reason: reason.into(),
                    });
                }
            }
        }
        self.catalog.sync_data()?;
        Ok(again)
    }

    fn create_part(&mut self) -> std::result::Result<(PathBuf, File), Error> {
        let dir = self.folder.join("Unfinished");
        loop {
            let path = dir.join(format!("moota-{}.part", self.next_part));
            self.next_part += 1;
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => {
                    self.owned_parts.insert(path.clone());
                    return Ok((path, file));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(Error::Local(e)),
            }
        }
    }

    fn delete_part(&mut self, part: &Path) -> std::io::Result<()> {
        self.owned_parts.remove(part);
        fs::remove_file(part)
    }

    fn clean_unfinished(&mut self) {
        for part in self.owned_parts.drain() {
            let _ = fs::remove_file(part);
        }
        // Only succeeds when empty, so a user's own files in Unfinished are left alone.
        let _ = fs::remove_dir(self.folder.join("Unfinished"));
    }

    fn fetch(
        &mut self,
        file: &PhoneFile,
        mut out: File,
        state: &mut Progress,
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
                state.done_bytes += piece.len() as u64;
                progress(state);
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
            let mut command = b"for f in".to_vec();
            let mut count = 0;
            let mut largest = 0u64;
            for &(path, size) in rest {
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
        let key = catalog_key(&item.file.path);
        let local = match self.known.get(&key) {
            Some(entry) => entry.local.clone(),
            None => self.free_name(&local_path(&item.file.relative)),
        };
        let target = self.files_path(&local);
        fs::create_dir_all(target.parent().expect("always inside Files"))?;
        let moved_old = if target.exists() {
            let old = free_older_path(self.folder, &self.stamp, &local)?;
            let older_base = self.folder.join("Older versions");
            let old_parent = old.parent().expect("always inside Older versions");
            let created_dirs = created_older_dirs(&older_base, old_parent);
            fs::create_dir_all(old_parent)?;
            fs::rename(&target, &old)?;
            Some((old, created_dirs))
        } else {
            None
        };
        if let Err(err) = fs::rename(&item.part, &target) {
            let mut message = format!("could not save {}", target.display());
            if let Some((old, created_dirs)) = moved_old {
                // Use symlink_metadata so even a broken symlink at target is never overwritten.
                let target_absent = matches!(
                    fs::symlink_metadata(&target),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound
                );
                if target_absent {
                    match fs::rename(&old, &target) {
                        Ok(()) => {
                            for dir in created_dirs {
                                let _ = fs::remove_dir(dir);
                            }
                        }
                        Err(restore_err) => {
                            message = format!(
                                "{message} (could not restore the previous copy ({restore_err}); it is still at {})",
                                old.display()
                            );
                        }
                    }
                } else {
                    message = format!(
                        "{message} (the previous copy is still at {})",
                        old.display()
                    );
                }
            }
            return Err(err).context(message);
        }
        self.owned_parts.remove(&item.part);
        let entry = Entry {
            phone: key.clone(),
            local,
            size: item.size,
            modified: item.file.modified,
            sha256: item.sha256.clone(),
        };
        let mut line = serde_json::to_vec(&entry)?;
        line.push(b'\n');
        self.catalog.write_all(&line)?;
        self.known.insert(key, entry);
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

fn is_our_part_name(name: &OsStr) -> bool {
    name.to_str()
        .and_then(|s| s.strip_prefix("moota-"))
        .and_then(|s| s.strip_suffix(".part"))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

fn remove_leftover_parts(dir: &Path) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("could not read {}", dir.display())),
    };
    for entry in entries {
        let entry = entry.with_context(|| format!("could not read {}", dir.display()))?;
        if !is_our_part_name(&entry.file_name()) {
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

/// Collects folders under "Older versions" (deepest first, down to the stamp folder)
/// that do not yet exist, so a failed move can clean up only what it created.
fn created_older_dirs(older_base: &Path, parent: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut cur = parent;
    while cur != older_base && cur.starts_with(older_base) {
        if cur.exists() {
            break;
        }
        dirs.push(cur.to_path_buf());
        match cur.parent() {
            Some(p) => cur = p,
            None => break,
        }
    }
    dirs
}

fn free_older_path(folder: &Path, stamp: &str, local: &str) -> Result<PathBuf> {
    let base = folder.join("Older versions");
    let mut n = 1u64;
    loop {
        let dir = if n == 1 {
            stamp.to_string()
        } else {
            format!("{stamp} ({n})")
        };
        let mut candidate = base.join(dir);
        candidate.extend(local.split('/'));
        match fs::symlink_metadata(&candidate) {
            Ok(_) => n += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(candidate),
            Err(e) => {
                return Err(e).with_context(|| {
                    format!(
                        "could not check for an older copy at {}",
                        candidate.display()
                    )
                });
            }
        }
    }
}

fn batch_len(files: &[&PhoneFile]) -> usize {
    let mut bytes = 0;
    let mut count = 0;
    for file in files.iter().take(BATCH_FILES) {
        bytes += file.size;
        if count > 0 && bytes > BATCH_BYTES {
            break;
        }
        count += 1;
    }
    count
}

fn read_catalog(path: &Path) -> Result<HashMap<String, Entry>> {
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

    #[test]
    fn older_version_path_never_reuses_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let first = free_older_path(dir.path(), "100", "Internal storage/a.txt").unwrap();
        assert_eq!(
            first,
            dir.path().join("Older versions/100/Internal storage/a.txt")
        );
        fs::create_dir_all(first.parent().unwrap()).unwrap();
        fs::write(&first, b"v1").unwrap();
        let second = free_older_path(dir.path(), "100", "Internal storage/a.txt").unwrap();
        assert_eq!(
            second,
            dir.path()
                .join("Older versions/100 (2)/Internal storage/a.txt")
        );
    }

    #[test]
    fn older_version_path_fails_when_folder_is_a_file() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Older versions"), b"not a folder").unwrap();
        assert!(free_older_path(dir.path(), "100", "Internal storage/a.txt").is_err());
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
    fn recognizes_only_our_part_names() {
        assert!(is_our_part_name(OsStr::new("moota-0.part")));
        assert!(is_our_part_name(OsStr::new("moota-17.part")));
        assert!(!is_our_part_name(OsStr::new("0")));
        assert!(!is_our_part_name(OsStr::new("moota-.part")));
        assert!(!is_our_part_name(OsStr::new("moota-x.part")));
        assert!(!is_our_part_name(OsStr::new("moota-1.part.txt")));
    }

    #[test]
    fn folder_lock_unlocks_even_when_a_clone_stays_open() {
        let dir = tempfile::tempdir().unwrap();
        let guard = FolderLock::take(dir.path()).unwrap();
        let leaked = guard.0.try_clone().unwrap();
        let err = FolderLock::take(dir.path()).err().unwrap();
        assert!(format!("{err:#}").contains("another backup is already writing to"));
        drop(guard);
        let again = FolderLock::take(dir.path()).unwrap();
        drop(again);
        drop(leaked);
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
            relative: "Internal storage/note.txt".into(),
        };

        let part1 = dir.path().join("Unfinished/moota-0.part");
        fs::write(&part1, b"one").unwrap();
        job.owned_parts.insert(part1.clone());
        job.keep(&Pending {
            file: &file,
            part: part1,
            sha256: "a".repeat(64),
            size: 3,
        })
        .unwrap();

        let missing = dir.path().join("Unfinished/moota-missing.part");
        let err = job
            .keep(&Pending {
                file: &file,
                part: missing,
                sha256: "b".repeat(64),
                size: 3,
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

        let part2 = dir.path().join("Unfinished/moota-1.part");
        fs::write(&part2, b"two").unwrap();
        job.owned_parts.insert(part2.clone());
        job.keep(&Pending {
            file: &file,
            part: part2,
            sha256: "b".repeat(64),
            size: 3,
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
}
