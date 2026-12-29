//! Finds equal checked copies and removes only copies the person selected.

use crate::backup::{append_catalog_entry, hash_file, read_catalog, Entry};
use crate::folder::FolderLock;
use crate::kinds::{kind_of, Kind};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::path::{Component, Path, PathBuf};

const CATALOG: &str = "catalog.jsonl";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Copy {
    pub id: String,
    pub local: String,
    pub modified: i64,
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    pub id: String,
    pub size: u64,
    pub keep: String,
    pub copies: Vec<Copy>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Found {
    pub groups: Vec<Group>,
    pub freeable_bytes: u64,
    pub changed_files: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Choice {
    pub group_id: String,
    pub keep: String,
    pub remove: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Skipped {
    pub id: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Removed {
    pub count: usize,
    pub bytes_freed: u64,
    pub stopped: bool,
    pub skipped: Vec<Skipped>,
}

/// Finds catalogued copies whose bytes still match the checked catalog record.
pub fn find(
    folder: &Path,
    stopped: &dyn Fn() -> bool,
    mut progress: impl FnMut(usize, usize),
) -> Result<Found> {
    let entries = read_catalog(&folder.join(CATALOG))?;
    let mut buckets: HashMap<(String, u64), HashMap<String, Entry>> = HashMap::new();
    for entry in entries.into_values() {
        if stopped() {
            bail!("Finding copies was stopped. Start again when ready");
        }
        if entry.size > 0 && valid_local(&entry.local) {
            buckets
                .entry((entry.sha256.clone(), entry.size))
                .or_default()
                .entry(entry.local.clone())
                .or_insert(entry);
        }
    }
    let candidates: Vec<_> = buckets
        .into_iter()
        .filter(|(_, copies)| copies.len() >= 2)
        .collect();
    let total = candidates.iter().map(|(_, c)| c.len()).sum();
    let mut checked = 0usize;
    let mut found = Found::default();
    for ((sha, size), copies) in candidates {
        // The id covers every catalogued copy, as in `remove`, so one that has since changed or
        // gone does not make the choice about the others invalid.
        let entries: Vec<Entry> = copies.into_values().collect();
        let id = group_id(&sha, size, &entries);
        let mut valid = Vec::new();
        for entry in entries {
            if stopped() {
                bail!("Finding copies was stopped. Start again when ready");
            }
            checked = checked.saturating_add(1);
            progress(checked, total);
            let path = checked_path(folder, &entry.local);
            if path.as_ref().is_ok_and(|p| file_matches(p, &entry)) {
                valid.push(entry);
            } else {
                found.changed_files = found.changed_files.saturating_add(1);
            }
        }
        if valid.len() < 2 {
            continue;
        }
        valid.sort_by(|a, b| a.local.cmp(&b.local));
        let mut copies: Vec<Copy> = valid
            .iter()
            .map(|e| Copy {
                id: copy_id(&e.local),
                local: e.local.clone(),
                modified: e.modified,
                kind: kind_of(&e.local),
            })
            .collect();
        let preferred = valid
            .iter()
            .min_by_key(|e| keep_key(e))
            .map(|e| copy_id(&e.local))
            .unwrap_or_default();
        found.freeable_bytes = found
            .freeable_bytes
            .saturating_add(size.saturating_mul(copies.len().saturating_sub(1) as u64));
        copies.sort_by(|a, b| a.local.cmp(&b.local));
        found.groups.push(Group {
            id,
            size,
            keep: preferred,
            copies,
        });
    }
    found.groups.sort_by(|a, b| {
        let af = a
            .size
            .saturating_mul(a.copies.len().saturating_sub(1) as u64);
        let bf = b
            .size
            .saturating_mul(b.copies.len().saturating_sub(1) as u64);
        bf.cmp(&af)
            .then_with(|| a.copies[0].local.cmp(&b.copies[0].local))
    });
    Ok(found)
}

/// Moves catalog references to the kept copy before deleting each selected file.
pub fn remove(folder: &Path, choices: &[Choice], stopped: &dyn Fn() -> bool) -> Result<Removed> {
    let _lock = FolderLock::take(folder)?;
    let mut catalog = read_catalog(&folder.join(CATALOG))?;
    let (groups, mut local_to_phones) = catalog_indexes(&catalog);
    let mut used = HashSet::new();
    let mut chosen_groups = HashSet::new();
    let mut validated = Vec::with_capacity(choices.len());
    for choice in choices {
        if !chosen_groups.insert(choice.group_id.clone()) {
            bail!("That group was chosen twice. Find copies again");
        }
        let group = groups
            .get(&choice.group_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("That choice is no longer valid. Find copies again"))?;
        let copies: HashMap<String, String> = group
            .iter()
            .map(|e| (copy_id(&e.local), e.local.clone()))
            .collect();
        if !copies.contains_key(&choice.keep)
            || choice.remove.contains(&choice.keep)
            || choice.remove.iter().any(|id| !copies.contains_key(id))
            || choice.remove.iter().collect::<HashSet<_>>().len() != choice.remove.len()
            || choice
                .remove
                .iter()
                .filter_map(|id| copies.get(id))
                .any(|local| !used.insert(local.clone()))
        {
            bail!("That choice is not valid. Find copies again and choose one copy to keep");
        }
        validated.push((choice, group, copies));
    }
    let mut output = Removed::default();
    for (choice, group, copies) in &validated {
        let keep_local = copies
            .get(&choice.keep)
            .ok_or_else(|| anyhow::anyhow!("That choice is not valid. Find copies again"))?;
        let kept = group
            .iter()
            .find(|e| &e.local == keep_local)
            .ok_or_else(|| anyhow::anyhow!("That choice is not valid. Find copies again"))?;
        for copy in &choice.remove {
            let local = copies
                .get(copy)
                .ok_or_else(|| anyhow::anyhow!("That choice is not valid. Find copies again"))?;
            if stopped() {
                output.stopped = true;
                return mark_remaining(output, &validated, choice, copy, "Removing was stopped");
            }
            let removing = group
                .iter()
                .find(|e| e.local == *local)
                .ok_or_else(|| anyhow::anyhow!("That choice is not valid. Find copies again"))?;
            let kept_path = checked_path(folder, &kept.local);
            let remove_path = checked_path(folder, local);
            let reason = match (kept_path, remove_path) {
                (Ok(kp), Ok(rp))
                    if !same_file(&kp, &rp)
                        && file_matches(&kp, kept)
                        && file_matches(&rp, removing) =>
                {
                    None
                }
                (Ok(_), Ok(_)) => Some("A copy changed or could not be checked. Find copies again"),
                _ => Some("A copy cannot be safely opened. Find copies again"),
            };
            if let Some(reason) = reason {
                output.skipped.push(Skipped {
                    id: copy_id(local),
                    reason: reason.into(),
                });
                continue;
            }
            let affected: Vec<Entry> = local_to_phones
                .get(local)
                .into_iter()
                .flatten()
                .filter_map(|phone| catalog.get(phone).cloned())
                .collect();
            if affected.is_empty() {
                output.skipped.push(Skipped {
                    id: copy_id(local),
                    reason: "This copy is no longer in the catalog. Find copies again".into(),
                });
                continue;
            }
            if affected
                .iter()
                .any(|entry| entry.sha256 != kept.sha256 || entry.size != kept.size)
            {
                output.skipped.push(Skipped {
                    id: copy_id(local),
                    reason: "Catalog entries disagree about this copy. Find copies again".into(),
                });
                continue;
            }
            let mut file = match OpenOptions::new()
                .read(true)
                .append(true)
                .open(folder.join(CATALOG))
            {
                Ok(file) => file,
                Err(_) => {
                    return mark_remaining(
                        output,
                        &validated,
                        choice,
                        copy,
                        "Catalog update stopped removal",
                    );
                }
            };
            for mut entry in affected {
                entry.local = kept.local.clone();
                if append_catalog_entry(&mut file, &entry).is_err() || file.sync_all().is_err() {
                    return mark_remaining(
                        output,
                        &validated,
                        choice,
                        copy,
                        "Catalog update stopped removal",
                    );
                }
                catalog.insert(entry.phone.clone(), entry);
            }
            local_to_phones.remove(local);
            let path = match checked_path(folder, local) {
                Ok(path) => path,
                Err(_) => {
                    output.skipped.push(Skipped {
                        id: copy_id(local),
                        reason: "Could not safely remove this copy".into(),
                    });
                    continue;
                }
            };
            if fs::remove_file(&path).is_err() {
                output.skipped.push(Skipped {
                    id: copy_id(local),
                    reason: "Could not remove this copy. Check the backup folder".into(),
                });
                continue;
            }
            let _ = remove_empty_parents(folder, &path);
            output.count = output.count.saturating_add(1);
            output.bytes_freed = output.bytes_freed.saturating_add(removing.size);
        }
    }
    Ok(output)
}

fn catalog_indexes(
    catalog: &HashMap<String, Entry>,
) -> (HashMap<String, Vec<Entry>>, HashMap<String, Vec<String>>) {
    let mut buckets: HashMap<(String, u64), HashMap<String, Entry>> = HashMap::new();
    let mut local_to_phones: HashMap<String, Vec<String>> = HashMap::new();
    for entry in catalog.values().filter(|entry| valid_local(&entry.local)) {
        local_to_phones
            .entry(entry.local.clone())
            .or_default()
            .push(entry.phone.clone());
        if entry.size > 0 {
            buckets
                .entry((entry.sha256.clone(), entry.size))
                .or_default()
                .entry(entry.local.clone())
                .or_insert_with(|| entry.clone());
        }
    }
    let mut groups = HashMap::new();
    for ((sha, size), copies) in buckets {
        if copies.len() < 2 {
            continue;
        }
        let entries: Vec<Entry> = copies.into_values().collect();
        groups.insert(group_id(&sha, size, &entries), entries);
    }
    (groups, local_to_phones)
}

fn mark_remaining<'a>(
    mut output: Removed,
    validated: &[(&'a Choice, Vec<Entry>, HashMap<String, String>)],
    current: &'a Choice,
    copy: &str,
    reason: &str,
) -> Result<Removed> {
    let mut mark = false;
    for (choice, _, _) in validated {
        for id in &choice.remove {
            if choice.group_id == current.group_id && id == copy {
                mark = true;
            }
            if mark {
                output.skipped.push(Skipped {
                    id: id.clone(),
                    reason: reason.into(),
                });
            }
        }
    }
    Ok(output)
}

fn valid_local(local: &str) -> bool {
    !local.is_empty()
        && !local.contains('\\')
        && local
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn checked_path(folder: &Path, local: &str) -> Result<PathBuf> {
    if !valid_local(local) {
        bail!("A backup path is not safe. Check the backup folder");
    }
    let base = folder.join("Files");
    let base_meta = fs::symlink_metadata(&base)
        .context("A copy cannot be safely opened. Check the backup folder")?;
    if base_meta.file_type().is_symlink() || !base_meta.is_dir() {
        bail!("A copy cannot be safely opened. Check the backup folder");
    }
    let mut path = base.clone();
    for part in Path::new(local).components() {
        let Component::Normal(name) = part else {
            bail!("A backup path is not safe. Check the backup folder")
        };
        path.push(name);
        let meta = fs::symlink_metadata(&path)
            .context("A copy cannot be safely opened. Check the backup folder")?;
        if meta.file_type().is_symlink() {
            bail!("A copy cannot be safely opened. Check the backup folder");
        }
    }
    if !path.starts_with(base) {
        bail!("A backup path is not safe. Check the backup folder");
    }
    Ok(path)
}

fn file_matches(path: &Path, entry: &Entry) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() == entry.size)
        && hash_file(path).is_ok_and(|sum| sum == entry.sha256)
}

fn same_file(a: &Path, b: &Path) -> bool {
    // Case-only aliases are treated as one file so removal errs on the side of not deleting.
    if a.to_string_lossy()
        .eq_ignore_ascii_case(&b.to_string_lossy())
    {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (fs::metadata(a), fs::metadata(b)) {
            (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
            _ => true,
        }
    }
    #[cfg(windows)]
    {
        // Windows cannot expose stable file identity here; deleting one hard-link name leaves its other name and data intact.
        match (fs::canonicalize(a), fs::canonicalize(b)) {
            (Ok(x), Ok(y)) => x == y,
            _ => true,
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

fn remove_empty_parents(folder: &Path, file: &Path) -> Result<()> {
    let base = folder.join("Files");
    let mut parent = file.parent();
    while let Some(dir) = parent {
        if dir == base || !dir.starts_with(&base) {
            break;
        }
        match fs::remove_dir(dir) {
            Ok(()) => parent = dir.parent(),
            Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => break,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => parent = dir.parent(),
            Err(e) => return Err(e).context("Could not tidy the backup folder"),
        }
    }
    Ok(())
}

fn copy_id(local: &str) -> String {
    digest(local.as_bytes())
}
fn group_id(sha: &str, size: u64, entries: &[Entry]) -> String {
    let mut data = format!("{sha}:{size}");
    let mut paths: Vec<_> = entries.iter().map(|e| e.local.as_str()).collect();
    paths.sort_unstable();
    for path in paths {
        data.push('\n');
        data.push_str(path);
    }
    digest(data.as_bytes())
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn keep_key(e: &Entry) -> (u8, i64, usize, &str) {
    let dcim = e
        .local
        .split('/')
        .any(|part| part.eq_ignore_ascii_case("DCIM"));
    (u8::from(!dcim), e.modified, e.local.len(), &e.local)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn put_entry(folder: &Path, phone: &str, local: &str, bytes: &[u8], modified: i64) {
        let path = folder.join("Files").join(local);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
        let entry = Entry {
            phone: phone.into(),
            local: local.into(),
            size: bytes.len() as u64,
            modified,
            sha256: digest(bytes),
        };
        let mut line = serde_json::to_vec(&entry).unwrap();
        line.push(b'\n');
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(folder.join(CATALOG))
            .unwrap()
            .write_all(&line)
            .unwrap();
    }

    #[test]
    fn rejects_hostile_local_paths() {
        for path in ["../x", "/x", "C:\\x", "a\\b"] {
            assert!(!valid_local(path));
        }
    }

    #[test]
    fn finds_and_removes_a_checked_copy_after_catalog_update() {
        let folder = tempfile::tempdir().unwrap();
        put_entry(folder.path(), "phone-a", "DCIM/a.jpg", b"same", 2);
        put_entry(folder.path(), "phone-b", "Pictures/b.jpg", b"same", 1);
        let found = find(folder.path(), &|| false, |_, _| {}).unwrap();
        assert_eq!(found.groups.len(), 1);
        assert_eq!(found.freeable_bytes, 4);
        assert_eq!(found.groups[0].keep, copy_id("DCIM/a.jpg"));
        let group = &found.groups[0];
        let result = remove(
            folder.path(),
            &[Choice {
                group_id: group.id.clone(),
                keep: group.keep.clone(),
                remove: vec![copy_id("Pictures/b.jpg")],
            }],
            &|| false,
        )
        .unwrap();
        assert_eq!(result.count, 1);
        assert_eq!(result.bytes_freed, 4);
        assert!(!folder.path().join("Files/Pictures/b.jpg").exists());
        let entries = read_catalog(&folder.path().join(CATALOG)).unwrap();
        assert_eq!(entries.get("phone-b").unwrap().local, "DCIM/a.jpg");
    }

    #[test]
    fn damaged_candidate_is_not_offered() {
        let folder = tempfile::tempdir().unwrap();
        put_entry(folder.path(), "phone-a", "a", b"same", 1);
        put_entry(folder.path(), "phone-b", "b", b"same", 2);
        fs::write(folder.path().join("Files/b"), b"edit").unwrap();
        let found = find(folder.path(), &|| false, |_, _| {}).unwrap();
        assert!(found.groups.is_empty());
        assert_eq!(found.changed_files, 1);
    }

    #[test]
    fn one_missing_copy_does_not_block_removing_another() {
        let folder = tempfile::tempdir().unwrap();
        for (phone, local) in [("phone-a", "a"), ("phone-b", "b"), ("phone-c", "c")] {
            put_entry(folder.path(), phone, local, b"same", 1);
        }
        fs::remove_file(folder.path().join("Files/c")).unwrap();
        let found = find(folder.path(), &|| false, |_, _| {}).unwrap();
        assert_eq!(found.changed_files, 1);
        let group = &found.groups[0];
        assert_eq!(group.copies.len(), 2);
        let result = remove(
            folder.path(),
            &[Choice {
                group_id: group.id.clone(),
                keep: copy_id("a"),
                remove: vec![copy_id("b")],
            }],
            &|| false,
        )
        .unwrap();
        assert_eq!(result.count, 1);
        assert!(folder.path().join("Files/a").exists());
        assert!(!folder.path().join("Files/b").exists());
    }

    #[test]
    fn keeping_and_removing_the_same_copy_is_refused() {
        let folder = tempfile::tempdir().unwrap();
        put_entry(folder.path(), "phone-a", "a", b"same", 1);
        put_entry(folder.path(), "phone-b", "b", b"same", 2);
        let found = find(folder.path(), &|| false, |_, _| {}).unwrap();
        let group = &found.groups[0];
        let error = remove(
            folder.path(),
            &[Choice {
                group_id: group.id.clone(),
                keep: copy_id("a"),
                remove: vec![copy_id("b"), copy_id("a")],
            }],
            &|| false,
        )
        .unwrap_err();
        assert!(error.to_string().contains("choose one copy to keep"));
        assert!(folder.path().join("Files/a").exists());
        assert!(folder.path().join("Files/b").exists());
    }

    #[test]
    fn a_copy_the_catalog_describes_in_two_ways_is_left_alone() {
        let folder = tempfile::tempdir().unwrap();
        put_entry(folder.path(), "phone-c", "b", b"older bytes", 1);
        put_entry(folder.path(), "phone-a", "a", b"same", 1);
        put_entry(folder.path(), "phone-b", "b", b"same", 2);
        let before = fs::read(folder.path().join(CATALOG)).unwrap();
        let found = find(folder.path(), &|| false, |_, _| {}).unwrap();
        let group = &found.groups[0];
        let result = remove(
            folder.path(),
            &[Choice {
                group_id: group.id.clone(),
                keep: copy_id("a"),
                remove: vec![copy_id("b")],
            }],
            &|| false,
        )
        .unwrap();
        assert_eq!(result.count, 0);
        assert!(result.skipped[0].reason.contains("disagree"));
        assert!(folder.path().join("Files/b").exists());
        assert_eq!(fs::read(folder.path().join(CATALOG)).unwrap(), before);
    }

    #[test]
    fn damaged_kept_file_skips_removal() {
        let folder = tempfile::tempdir().unwrap();
        put_entry(folder.path(), "phone-a", "a", b"same", 1);
        put_entry(folder.path(), "phone-b", "b", b"same", 2);
        let found = find(folder.path(), &|| false, |_, _| {}).unwrap();
        let group = &found.groups[0];
        let keep_local = group
            .copies
            .iter()
            .find(|c| c.id == group.keep)
            .unwrap()
            .local
            .clone();
        fs::write(folder.path().join("Files").join(&keep_local), b"oops").unwrap();
        let result = remove(
            folder.path(),
            &[Choice {
                group_id: group.id.clone(),
                keep: group.keep.clone(),
                remove: vec![copy_id("b")],
            }],
            &|| false,
        )
        .unwrap();
        assert_eq!(result.count, 0);
        assert_eq!(result.skipped.len(), 1);
        assert!(result.skipped[0].reason.contains("changed"));
        assert!(folder.path().join("Files/b").exists());
    }

    #[test]
    fn catalog_update_before_delete_leaves_both_paths_on_good_bytes() {
        let folder = tempfile::tempdir().unwrap();
        put_entry(folder.path(), "phone-a", "a", b"same", 1);
        put_entry(folder.path(), "phone-b", "b", b"same", 2);
        let mut updated = read_catalog(&folder.path().join(CATALOG)).unwrap()["phone-b"].clone();
        updated.local = "a".into();
        let mut line = serde_json::to_vec(&updated).unwrap();
        line.push(b'\n');
        let mut catalog = OpenOptions::new()
            .append(true)
            .open(folder.path().join(CATALOG))
            .unwrap();
        catalog.write_all(&line).unwrap();
        catalog.sync_all().unwrap();
        let entries = read_catalog(&folder.path().join(CATALOG)).unwrap();
        for entry in entries.values() {
            assert_eq!(
                fs::read(folder.path().join("Files").join(&entry.local)).unwrap(),
                b"same"
            );
        }
        assert!(folder.path().join("Files/b").exists());
    }

    #[test]
    fn hostile_catalog_paths_are_never_offered() {
        let folder = tempfile::tempdir().unwrap();
        put_entry(folder.path(), "safe", "safe", b"same", 1);
        for (phone, local) in [("parent", "../x"), ("absolute", "/x"), ("windows", "C:\\x")] {
            let entry = Entry {
                phone: phone.into(),
                local: local.into(),
                size: 4,
                modified: 1,
                sha256: digest(b"same"),
            };
            let mut line = serde_json::to_vec(&entry).unwrap();
            line.push(b'\n');
            OpenOptions::new()
                .append(true)
                .open(folder.path().join(CATALOG))
                .unwrap()
                .write_all(&line)
                .unwrap();
        }
        let found = find(folder.path(), &|| false, |_, _| {}).unwrap();
        assert!(found.groups.is_empty());
    }

    #[test]
    fn removing_twice_is_refused_without_another_change() {
        let folder = tempfile::tempdir().unwrap();
        put_entry(folder.path(), "phone-a", "a", b"same", 1);
        put_entry(folder.path(), "phone-b", "b", b"same", 2);
        let found = find(folder.path(), &|| false, |_, _| {}).unwrap();
        let group = &found.groups[0];
        let choice = Choice {
            group_id: group.id.clone(),
            keep: group.keep.clone(),
            remove: vec![copy_id("b")],
        };
        remove(folder.path(), std::slice::from_ref(&choice), &|| false).unwrap();
        let before = fs::read(folder.path().join(CATALOG)).unwrap();
        let err = remove(folder.path(), &[choice], &|| false).unwrap_err();
        assert!(format!("{err}").contains("Find copies again"));
        assert_eq!(fs::read(folder.path().join(CATALOG)).unwrap(), before);
    }

    #[test]
    fn stop_after_first_delete_returns_partial_count() {
        use std::cell::Cell;
        let folder = tempfile::tempdir().unwrap();
        for (i, local) in ["a", "b", "c", "d"].iter().enumerate() {
            put_entry(folder.path(), &format!("p{i}"), local, b"same", i as i64);
        }
        let found = find(folder.path(), &|| false, |_, _| {}).unwrap();
        let group = &found.groups[0];
        let choice = Choice {
            group_id: group.id.clone(),
            keep: group.keep.clone(),
            remove: group
                .copies
                .iter()
                .filter(|c| c.id != group.keep)
                .map(|c| c.id.clone())
                .collect(),
        };
        let checks = Cell::new(0);
        let result = remove(folder.path(), &[choice], &|| {
            checks.set(checks.get() + 1);
            checks.get() > 1
        })
        .unwrap();
        assert_eq!(result.count, 1);
        assert!(result.stopped);
        assert_eq!(result.skipped.len(), 2);
    }

    #[test]
    fn kept_or_candidate_changed_after_find_is_never_deleted() {
        let folder = tempfile::tempdir().unwrap();
        put_entry(folder.path(), "phone-a", "a", b"same", 1);
        put_entry(folder.path(), "phone-b", "b", b"same", 2);
        let found = find(folder.path(), &|| false, |_, _| {}).unwrap();
        let group = &found.groups[0];
        fs::write(folder.path().join("Files/a"), b"diff").unwrap();
        let result = remove(
            folder.path(),
            &[Choice {
                group_id: group.id.clone(),
                keep: group.keep.clone(),
                remove: vec![copy_id("b")],
            }],
            &|| false,
        )
        .unwrap();
        assert_eq!(result.count, 0);
        assert_eq!(result.skipped.len(), 1);
        assert!(folder.path().join("Files/b").exists());

        fs::write(folder.path().join("Files/a"), b"same").unwrap();
        fs::write(folder.path().join("Files/b"), b"diff").unwrap();
        let again = remove(
            folder.path(),
            &[Choice {
                group_id: group.id.clone(),
                keep: group.keep.clone(),
                remove: vec![copy_id("b")],
            }],
            &|| false,
        )
        .unwrap();
        assert_eq!(again.count, 0);
        assert!(folder.path().join("Files/b").exists());
    }

    #[test]
    fn refuses_files_root_symlink() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let folder = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            fs::create_dir(outside.path().join("Files")).unwrap();
            put_entry(folder.path(), "phone-a", "a", b"same", 1);
            put_entry(folder.path(), "phone-b", "b", b"same", 2);
            let files = folder.path().join("Files");
            fs::rename(&files, folder.path().join("Files.old")).unwrap();
            symlink(outside.path().join("Files"), &files).unwrap();
            let found = find(folder.path(), &|| false, |_, _| {}).unwrap();
            assert!(found.groups.is_empty());
            assert!(checked_path(folder.path(), "a").is_err());
        }
    }

    #[test]
    fn duplicate_group_choice_is_refused_before_changes() {
        let folder = tempfile::tempdir().unwrap();
        put_entry(folder.path(), "phone-a", "a", b"same", 1);
        put_entry(folder.path(), "phone-b", "b", b"same", 2);
        let found = find(folder.path(), &|| false, |_, _| {}).unwrap();
        let group = &found.groups[0];
        let choice = Choice {
            group_id: group.id.clone(),
            keep: group.keep.clone(),
            remove: vec![copy_id("b")],
        };
        let result = remove(folder.path(), &[choice.clone(), choice], &|| false);
        assert!(result.is_err());
        assert!(folder.path().join("Files/b").exists());
    }

    #[test]
    fn catalog_append_starts_after_a_torn_line() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(CATALOG);
        fs::write(&path, b"{broken").unwrap();
        let entry = Entry {
            phone: "phone-a".into(),
            local: "a".into(),
            size: 4,
            modified: 1,
            sha256: digest(b"same"),
        };
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .open(&path)
            .unwrap();
        append_catalog_entry(&mut file, &entry).unwrap();
        file.sync_all().unwrap();
        assert_eq!(
            read_catalog(&path).unwrap().get("phone-a").unwrap().local,
            "a"
        );
    }

    #[test]
    fn removing_three_thousand_groups_uses_one_catalog_index() {
        let folder = tempfile::tempdir().unwrap();
        for n in 0..3000 {
            let bytes = format!("invented-{n:04}");
            let a = format!("keep/{n:04}");
            let b = format!("remove/{n:04}");
            put_entry(folder.path(), &format!("a-{n}"), &a, bytes.as_bytes(), n);
            put_entry(
                folder.path(),
                &format!("b-{n}"),
                &b,
                bytes.as_bytes(),
                n + 1,
            );
        }
        let found = find(folder.path(), &|| false, |_, _| {}).unwrap();
        let choices: Vec<Choice> = found
            .groups
            .iter()
            .map(|group| Choice {
                group_id: group.id.clone(),
                keep: group.keep.clone(),
                remove: group
                    .copies
                    .iter()
                    .filter(|copy| copy.id != group.keep)
                    .map(|copy| copy.id.clone())
                    .collect(),
            })
            .collect();
        let started = std::time::Instant::now();
        let result = remove(folder.path(), &choices, &|| false).unwrap();
        // Generous, because every step is synced to disk and a busy machine is slow at that.
        assert!(started.elapsed() < std::time::Duration::from_secs(120));
        assert_eq!(result.count, 3000);
    }

    #[cfg(unix)]
    #[test]
    fn failed_delete_is_skipped_and_later_copy_is_removed() {
        use std::os::unix::fs::PermissionsExt;
        let folder = tempfile::tempdir().unwrap();
        put_entry(folder.path(), "keep-phone", "DCIM/keep", b"same", 1);
        put_entry(folder.path(), "bad-phone", "locked/bad", b"same", 2);
        put_entry(folder.path(), "good-phone", "good/good", b"same", 3);
        let found = find(folder.path(), &|| false, |_, _| {}).unwrap();
        let group = &found.groups[0];
        let choice = Choice {
            group_id: group.id.clone(),
            keep: copy_id("DCIM/keep"),
            remove: vec![copy_id("locked/bad"), copy_id("good/good")],
        };
        let parent = folder.path().join("Files/locked");
        let original = fs::metadata(&parent).unwrap().permissions();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o555)).unwrap();
        let result = remove(folder.path(), &[choice], &|| false).unwrap();
        fs::set_permissions(&parent, original).unwrap();
        assert_eq!(result.count, 1);
        assert_eq!(result.bytes_freed, 4);
        assert_eq!(result.skipped.len(), 1);
        assert!(result.skipped[0].reason.contains("Could not remove"));
        assert!(folder.path().join("Files/locked/bad").exists());
        assert!(!folder.path().join("Files/good/good").exists());
        let catalog = read_catalog(&folder.path().join(CATALOG)).unwrap();
        assert_eq!(catalog.get("bad-phone").unwrap().local, "DCIM/keep");
        assert_catalog_files_are_good(folder.path(), &catalog);
    }

    #[cfg(unix)]
    fn assert_catalog_files_are_good(folder: &Path, entries: &HashMap<String, Entry>) {
        for entry in entries.values() {
            let path = checked_path(folder, &entry.local).unwrap();
            assert!(file_matches(&path, entry));
        }
    }

    #[test]
    fn stopped_removal_leaves_catalog_and_files_untouched() {
        let folder = tempfile::tempdir().unwrap();
        put_entry(folder.path(), "phone-a", "a", b"same", 1);
        put_entry(folder.path(), "phone-b", "b", b"same", 2);
        let found = find(folder.path(), &|| false, |_, _| {}).unwrap();
        let group = &found.groups[0];
        let result = remove(
            folder.path(),
            &[Choice {
                group_id: group.id.clone(),
                keep: group.keep.clone(),
                remove: vec![copy_id("b")],
            }],
            &|| true,
        );
        let result = result.unwrap();
        assert_eq!(result.count, 0);
        assert!(result.stopped);
        assert_eq!(result.skipped.len(), 1);
        assert!(folder.path().join("Files/a").exists());
        assert!(folder.path().join("Files/b").exists());
    }

    #[test]
    fn invalid_choice_is_refused_before_any_file_changes() {
        let folder = tempfile::tempdir().unwrap();
        put_entry(folder.path(), "phone-a", "a", b"same", 1);
        put_entry(folder.path(), "phone-b", "b", b"same", 2);
        let found = find(folder.path(), &|| false, |_, _| {}).unwrap();
        let group = &found.groups[0];
        let before = fs::read(folder.path().join(CATALOG)).unwrap();
        let result = remove(
            folder.path(),
            &[Choice {
                group_id: group.id.clone(),
                keep: copy_id("missing"),
                remove: vec![copy_id("b")],
            }],
            &|| false,
        );
        assert!(result.is_err());
        assert_eq!(fs::read(folder.path().join(CATALOG)).unwrap(), before);
        assert!(folder.path().join("Files/a").exists());
        assert!(folder.path().join("Files/b").exists());
    }

    #[cfg(unix)]
    #[test]
    fn hard_link_is_not_removed_as_a_copy() {
        let folder = tempfile::tempdir().unwrap();
        put_entry(folder.path(), "phone-a", "a", b"same", 1);
        fs::hard_link(folder.path().join("Files/a"), folder.path().join("Files/b")).unwrap();
        let entry = Entry {
            phone: "phone-b".into(),
            local: "b".into(),
            size: 4,
            modified: 2,
            sha256: digest(b"same"),
        };
        let mut line = serde_json::to_vec(&entry).unwrap();
        line.push(b'\n');
        OpenOptions::new()
            .append(true)
            .open(folder.path().join(CATALOG))
            .unwrap()
            .write_all(&line)
            .unwrap();
        let found = find(folder.path(), &|| false, |_, _| {}).unwrap();
        assert_eq!(found.groups.len(), 1);
        let group = &found.groups[0];
        let result = remove(
            folder.path(),
            &[Choice {
                group_id: group.id.clone(),
                keep: group.keep.clone(),
                remove: vec![copy_id("b")],
            }],
            &|| false,
        )
        .unwrap();
        assert_eq!(result.count, 0);
        assert_eq!(result.skipped.len(), 1);
        assert!(folder.path().join("Files/a").exists());
        assert!(folder.path().join("Files/b").exists());
    }

    #[test]
    fn refuses_when_backup_holds_folder_lock() {
        let folder = tempfile::tempdir().unwrap();
        let _lock = FolderLock::take(folder.path()).unwrap();
        let result = remove(folder.path(), &[], &|| false);
        assert!(result.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_swapped_for_a_link_is_never_deleted_through() {
        use std::os::unix::fs::symlink;
        let folder = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        put_entry(folder.path(), "phone-a", "a", b"same", 1);
        put_entry(folder.path(), "phone-b", "Old/b", b"same", 2);
        let found = find(folder.path(), &|| false, |_, _| {}).unwrap();
        fs::write(outside.path().join("b"), b"same").unwrap();
        fs::remove_dir_all(folder.path().join("Files/Old")).unwrap();
        symlink(outside.path(), folder.path().join("Files/Old")).unwrap();
        let result = remove(
            folder.path(),
            &[Choice {
                group_id: found.groups[0].id.clone(),
                keep: copy_id("a"),
                remove: vec![copy_id("Old/b")],
            }],
            &|| false,
        )
        .unwrap();
        assert_eq!(result.count, 0);
        assert!(result.skipped[0].reason.contains("safely opened"));
        assert_eq!(fs::read(outside.path().join("b")).unwrap(), b"same");
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlink_catalog_path() {
        use std::os::unix::fs::symlink;
        let folder = tempfile::tempdir().unwrap();
        put_entry(folder.path(), "phone-a", "a", b"same", 1);
        let path = folder.path().join("Files/b");
        symlink("a", &path).unwrap();
        let entry = Entry {
            phone: "phone-b".into(),
            local: "b".into(),
            size: 4,
            modified: 1,
            sha256: digest(b"same"),
        };
        let mut line = serde_json::to_vec(&entry).unwrap();
        line.push(b'\n');
        OpenOptions::new()
            .append(true)
            .open(folder.path().join(CATALOG))
            .unwrap()
            .write_all(&line)
            .unwrap();
        let found = find(folder.path(), &|| false, |_, _| {}).unwrap();
        assert!(found.groups.is_empty());
        assert_eq!(found.changed_files, 1);
    }
}
