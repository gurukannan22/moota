//! Shared backup-folder helpers: locking, atomic writes, `Unfinished` parts, and `Older versions`.

use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Unlocks explicitly on drop so a descriptor briefly inherited by a child process
/// cannot keep the backup folder locked after this run ends.
pub(crate) struct FolderLock(File);

impl FolderLock {
    pub(crate) fn take(folder: &Path) -> Result<Self> {
        Self::try_take(folder)?
            .with_context(|| format!("another backup is already writing to {}", folder.display()))
    }

    pub(crate) fn try_take(folder: &Path) -> Result<Option<Self>> {
        // Avoid File::create so an existing lock file held by another job is not truncated.
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(folder.join("in-use.lock"))
            .with_context(|| format!("could not lock {}", folder.display()))?;
        match fs4::fs_std::FileExt::try_lock_exclusive(&file) {
            Ok(true) => Ok(Some(FolderLock(file))),
            Ok(false) => Ok(None),
            Err(e) => Err(e).with_context(|| format!("could not lock {}", folder.display())),
        }
    }
}

impl Drop for FolderLock {
    fn drop(&mut self) {
        let _ = fs4::fs_std::FileExt::unlock(&self.0);
    }
}

/// Owns temporary `moota-*.part` files inside `<folder>/Unfinished`.
pub(crate) struct Parts {
    folder: PathBuf,
    owned_parts: HashSet<PathBuf>,
    next_part: u64,
}

impl Parts {
    pub(crate) fn open(folder: &Path) -> Result<Self> {
        let unfinished = folder.join("Unfinished");
        fs::create_dir_all(&unfinished)?;
        remove_leftover_parts(&unfinished)?;
        Ok(Parts {
            folder: folder.to_path_buf(),
            owned_parts: HashSet::new(),
            next_part: 0,
        })
    }

    pub(crate) fn create(&mut self) -> io::Result<(PathBuf, File)> {
        let dir = self.folder.join("Unfinished");
        loop {
            let path = dir.join(format!("moota-{}.part", self.next_part));
            self.next_part += 1;
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => {
                    self.owned_parts.insert(path.clone());
                    return Ok((path, file));
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
    }

    pub(crate) fn delete(&mut self, part: &Path) -> io::Result<()> {
        self.owned_parts.remove(part);
        fs::remove_file(part)
    }

    pub(crate) fn placed(&mut self, part: &Path) {
        self.owned_parts.remove(part);
    }

    pub(crate) fn clean(&mut self) {
        for part in self.owned_parts.drain() {
            let _ = fs::remove_file(part);
        }
        // Only succeeds when empty, so a user's own files in Unfinished are left alone.
        let _ = fs::remove_dir(self.folder.join("Unfinished"));
    }
}

impl Drop for Parts {
    fn drop(&mut self) {
        self.clean();
    }
}

/// Moves `part` to `target`, moving any existing entry (including a broken symlink) to
/// `Older versions/<stamp>/<older_local>` first and restoring it if the final rename fails.
pub(crate) fn put_in_place(
    folder: &Path,
    stamp: &str,
    older_local: &str,
    part: &Path,
    target: &Path,
) -> Result<()> {
    let parent = target
        .parent()
        .with_context(|| format!("{} has no parent folder", target.display()))?;
    fs::create_dir_all(parent).with_context(|| format!("could not create {}", parent.display()))?;
    // Use symlink_metadata so a broken symlink at target is moved aside rather than overwritten.
    let moved_old = match fs::symlink_metadata(target) {
        Ok(_) => {
            let old = free_older_path(folder, stamp, older_local)?;
            let older_base = folder.join("Older versions");
            let old_parent = old.parent().expect("always inside Older versions");
            let created_dirs = created_older_dirs(&older_base, old_parent);
            fs::create_dir_all(old_parent)?;
            fs::rename(target, &old)?;
            Some((old, created_dirs))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(e).with_context(|| format!("could not check {}", target.display()));
        }
    };
    if let Err(err) = fs::rename(part, target) {
        let mut message = format!("could not save {}", target.display());
        if let Some((old, created_dirs)) = moved_old {
            // Use symlink_metadata so even a broken symlink at target is never overwritten.
            let target_absent = matches!(
                fs::symlink_metadata(target),
                Err(e) if e.kind() == io::ErrorKind::NotFound
            );
            if target_absent {
                match fs::rename(&old, target) {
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
    Ok(())
}

pub(crate) fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let data = serde_json::to_vec_pretty(value)?;
    let parent = path
        .parent()
        .with_context(|| format!("{} has no parent folder", path.display()))?;
    let name = path.file_name().and_then(OsStr::to_str).unwrap_or("file");
    let pid = std::process::id();
    let mut n = 0u64;
    let (tmp_path, mut file) = loop {
        let candidate = parent.join(format!(".{name}.{pid}.{n}.tmp"));
        n += 1;
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => break (candidate, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    };
    let result = (|| -> Result<()> {
        file.write_all(&data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

pub(crate) fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

pub(crate) fn is_our_part_name(name: &OsStr) -> bool {
    name.to_str()
        .and_then(|s| s.strip_prefix("moota-"))
        .and_then(|s| s.strip_suffix(".part"))
        .is_some_and(is_ascii_digits)
}

pub(crate) fn remove_leftover_parts(dir: &Path) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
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

/// Collects folders under "Older versions" (deepest first, down to the stamp folder)
/// that do not yet exist, so a failed move can clean up only what it created.
pub(crate) fn created_older_dirs(older_base: &Path, parent: &Path) -> Vec<PathBuf> {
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

pub(crate) fn free_older_path(folder: &Path, stamp: &str, local: &str) -> Result<PathBuf> {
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
        check_older_parents(folder, &candidate)?;
        match fs::symlink_metadata(&candidate) {
            Ok(_) => n += 1,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(candidate),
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

/// Checks each parent from `Older versions` down without following links so Windows and Mac
/// fail the same way when a file or link sits in the path.
pub(crate) fn check_older_parents(folder: &Path, candidate: &Path) -> Result<()> {
    let Some(parent) = candidate.parent() else {
        return Ok(());
    };
    let Ok(rel) = parent.strip_prefix(folder) else {
        return Ok(());
    };
    let mut current = folder.to_path_buf();
    for part in rel.components() {
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.is_dir() => continue,
            Ok(_) => {
                bail!(
                    "could not save an older copy because {} is not a folder",
                    current.display()
                );
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("could not check for an older copy at {}", current.display())
                });
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn older_version_path_fails_when_middle_parent_is_a_file() {
        // Older versions itself is a file (also verifies the error names the path).
        let dir1 = tempfile::tempdir().unwrap();
        let older = dir1.path().join("Older versions");
        fs::write(&older, b"not a folder").unwrap();
        let err1 = free_older_path(dir1.path(), "100", "Internal storage/a.txt").unwrap_err();
        assert!(format!("{err1:#}").contains(&older.display().to_string()));

        // A file in the middle of the path (stamp folder is a file).
        let dir2 = tempfile::tempdir().unwrap();
        let stamp_dir = dir2.path().join("Older versions").join("100");
        fs::create_dir_all(stamp_dir.parent().unwrap()).unwrap();
        fs::write(&stamp_dir, b"not a folder").unwrap();
        let err2 = free_older_path(dir2.path(), "100", "Internal storage/a.txt").unwrap_err();
        assert!(format!("{err2:#}").contains(&stamp_dir.display().to_string()));

        // A deeper folder inside the path is a file.
        let dir3 = tempfile::tempdir().unwrap();
        let inner = dir3
            .path()
            .join("Older versions")
            .join("100")
            .join("Internal storage");
        fs::create_dir_all(inner.parent().unwrap()).unwrap();
        fs::write(&inner, b"not a folder").unwrap();
        let err3 = free_older_path(dir3.path(), "100", "Internal storage/a.txt").unwrap_err();
        assert!(format!("{err3:#}").contains(&inner.display().to_string()));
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

    #[cfg(unix)]
    #[test]
    fn put_in_place_moves_broken_symlink_aside() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let mut parts = Parts::open(dir.path()).unwrap();
        let target = dir.path().join("Personal/messages.jsonl");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        let missing_dest = dir.path().join("does-not-exist");
        symlink(&missing_dest, &target).unwrap();

        let (part, mut f) = parts.create().unwrap();
        f.write_all(b"new").unwrap();
        drop(f);

        put_in_place(dir.path(), "100", "Personal/messages.jsonl", &part, &target).unwrap();
        parts.placed(&part);

        assert_eq!(fs::read(&target).unwrap(), b"new");
        let moved = dir
            .path()
            .join("Older versions/100/Personal/messages.jsonl");
        let meta = fs::symlink_metadata(&moved).unwrap();
        assert!(meta.file_type().is_symlink());
        assert_eq!(fs::read_link(&moved).unwrap(), missing_dest);
    }

    #[test]
    fn put_in_place_fails_when_file_blocks_target_folder() {
        let dir = tempfile::tempdir().unwrap();
        let mut parts = Parts::open(dir.path()).unwrap();
        let personal = dir.path().join("Personal");
        fs::write(&personal, b"not a folder").unwrap();
        let target = personal.join("messages.jsonl");

        let (part, mut f) = parts.create().unwrap();
        f.write_all(b"new").unwrap();
        drop(f);

        let err =
            put_in_place(dir.path(), "100", "Personal/messages.jsonl", &part, &target).unwrap_err();
        assert!(format!("{err:#}").contains("could not create"));
        assert_eq!(fs::read(&personal).unwrap(), b"not a folder");
        assert!(part.exists());
    }
}
