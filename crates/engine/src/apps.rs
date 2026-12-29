//! Lists installed third-party apps, copies their installer files, and records which app
//! data Android keeps locked away from a computer.

use crate::adb::{quote, Error, Server, ShellOutput, Sync, MAX_COMMAND, MAX_PATH};
use crate::folder::{free_older_path, put_in_place, Parts};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

const APPS_DIR: &str = "Apps";
const APP_JSON: &str = "app.json";
const MAX_PACKAGE_LEN: usize = 200;
const MAX_APK_NAME_LEN: usize = 240;
const MAX_VERSION_NAME_LEN: usize = 200;
const MAX_APP_JSON_BYTES: u64 = 1024 * 1024;
const MAX_FETCH_ATTEMPTS: usize = 2;

const LIST_REFUSED: &str = "Android would not let Moota list the apps on this phone";
const PATH_REFUSED: &str = "Android would not let Moota read this app's installer location.";
const REMOVED_REASON: &str =
    "Android no longer lists an installer for this app. It may have been removed from the phone.";
const BAD_PATH_REASON: &str = "Android returned an installer path Moota could not use.";
const CASE_COLLISION_REASON: &str =
    "Two installer files for this app have the same name or differ only in letter case.";
const PACKAGE_CASE_COLLISION_REASON: &str =
    "Another app has the same name apart from capital letters, so this one could not be saved.";
const SIZE_READ_REASON: &str = "The phone could not check the size of this app's installer files.";
const COPY_REFUSED_REASON: &str = "Android would not let Moota copy one of this app's installers.";
const CHANGED_REASON: &str = "An installer file kept changing while it was being copied.";
const CHECK_REFUSED_REASON: &str =
    "The phone could not check this app's installer files after copying.";
const MOVE_OLD_REASON: &str = "could not move the previous copy of an app to Older versions. \
     Check free space and folder permissions";
const PLACE_APK_REASON: &str = "could not save an app's installer files in the backup folder. \
     Check free space and folder permissions";
const PLACE_MANIFEST_REASON: &str = "could not save an app's details in the backup folder. \
     Check free space and folder permissions";

const RESERVED_STEMS: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageList {
    pub packages: Vec<String>,
    pub bad_lines: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApkPath {
    pub phone_path: String,
    pub file_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPaths {
    pub files: Vec<ApkPath>,
    pub bad_lines: usize,
    pub case_collision: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppVersion {
    pub version_code: Option<i64>,
    pub version_name: Option<String>,
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppFile {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppManifest {
    pub package: String,
    pub version_code: Option<i64>,
    pub version_name: Option<String>,
    pub label: Option<String>,
    pub files: Vec<AppFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppResult {
    pub package: String,
    pub saved: bool,
    pub already_saved: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppsProgress {
    pub done: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppsReport {
    pub apps: Vec<AppResult>,
    /// Every listed app, because Android does not hand over data kept inside apps to a computer.
    pub locked: Vec<String>,
    pub problems: Vec<String>,
    pub refused: Option<String>,
}

struct StagedFile {
    name: String,
    part: PathBuf,
    size: u64,
    sha256: String,
}

enum PathLookup {
    Found(ParsedPaths),
    Removed,
    Refused(String),
}

enum FetchOutcome {
    Staged(Vec<StagedFile>),
    Failed(String),
}

/// Lists installed third-party apps for user 0, validates every package name, and saves each
/// app's installer files into `<folder>/Apps/<package>/`.
///
/// The caller must already hold the backup folder lock and `folder` must exist. Every listed
/// app is always recorded in `report.locked` because Android keeps private app data locked.
pub fn save_apps(server: &Server, serial: &str, folder: &Path, stamp: &str) -> Result<AppsReport> {
    let mut report = AppsReport::default();
    save_apps_into(server, serial, folder, stamp, &mut report, &mut |_| {})?;
    Ok(report)
}

/// Same as [`save_apps`], filling `report` as each step finishes so a stop or lost phone
/// leaves completed app results and the locked list in the report.
pub(crate) fn save_apps_into(
    server: &Server,
    serial: &str,
    folder: &Path,
    stamp: &str,
    report: &mut AppsReport,
    progress: &mut dyn FnMut(&AppsProgress),
) -> Result<()> {
    server.check_stopped()?;
    let list = match list_packages(server, serial) {
        Ok(list) => list,
        Err(Error::Refused(reason)) => {
            report.refused = Some(reason);
            return Ok(());
        }
        Err(err) => return Err(err.into()),
    };

    report.locked = list.packages.clone();
    push_counted(
        &mut report.problems,
        list.bad_lines,
        "1 line in the app list could not be read and was skipped.",
        "lines in the app list could not be read and were skipped.",
    );

    let total = list.packages.len();
    progress(&AppsProgress { done: 0, total });

    if list.packages.is_empty() {
        return Ok(());
    }

    let mut parts = Parts::open(folder)?;
    let mut sync: Option<Sync> = None;
    let mut bad_path_lines = 0usize;
    let mut seen_packages_lower = HashSet::with_capacity(total);

    for (index, package) in list.packages.iter().enumerate() {
        server.check_stopped()?;
        // Android distinguishes package names by case, while Mac and Windows folders do not.
        let outcome = if seen_packages_lower.insert(package.to_ascii_lowercase()) {
            save_one_app(
                server,
                serial,
                folder,
                stamp,
                &mut parts,
                &mut sync,
                package,
                &mut bad_path_lines,
            )?
        } else {
            failed_app(package, PACKAGE_CASE_COLLISION_REASON)
        };
        report.apps.push(outcome);
        progress(&AppsProgress {
            done: index + 1,
            total,
        });
    }

    push_counted(
        &mut report.problems,
        bad_path_lines,
        "1 installer path could not be read and was skipped.",
        "installer paths could not be read and were skipped.",
    );
    parts.clean();
    Ok(())
}

/// Runs `pm list packages -3 --user 0` and parses package names strictly.
pub fn list_packages(server: &Server, serial: &str) -> crate::adb::Result<PackageList> {
    server.check_stopped()?;
    let out = server.shell(
        serial,
        b"pm list packages -3 --user 0",
        server.command_quiet_limit(),
    )?;
    check_list_output(&out)?;
    parse_package_list(&out.stdout)
}

/// Parses `pm list packages` output, refusing error lines and counting invalid package lines.
pub fn parse_package_list(stdout: &[u8]) -> crate::adb::Result<PackageList> {
    let mut packages = Vec::new();
    let mut seen = HashSet::new();
    let mut bad_lines = 0usize;

    for raw_line in stdout.split(|&b| b == b'\n') {
        let raw_line = strip_cr(raw_line);
        if raw_line.is_empty() {
            continue;
        }
        let Ok(line) = std::str::from_utf8(raw_line) else {
            bad_lines = bad_lines.saturating_add(1);
            continue;
        };
        if !line.starts_with("package:") && is_pm_error_line(line) {
            return Err(Error::Refused(LIST_REFUSED.to_string()));
        }
        let Some(name) = line.strip_prefix("package:") else {
            bad_lines = bad_lines.saturating_add(1);
            continue;
        };
        if !is_valid_package_name(name) {
            bad_lines = bad_lines.saturating_add(1);
            continue;
        }
        if seen.insert(name.to_string()) {
            packages.push(name.to_string());
        }
    }

    Ok(PackageList {
        packages,
        bad_lines,
    })
}

/// Parses `pm path --user 0 <package>` output, validating every path and checking for names
/// that differ only in letter case.
pub fn parse_package_paths(stdout: &[u8]) -> crate::adb::Result<ParsedPaths> {
    let mut files = Vec::new();
    let mut seen_lower = HashSet::new();
    let mut bad_lines = 0usize;
    let mut case_collision = false;

    for raw_line in stdout.split(|&b| b == b'\n') {
        let raw_line = strip_cr(raw_line);
        if raw_line.is_empty() {
            continue;
        }
        let Ok(line) = std::str::from_utf8(raw_line) else {
            bad_lines = bad_lines.saturating_add(1);
            continue;
        };
        if !line.starts_with("package:") && is_pm_error_line(line) {
            return Err(Error::Refused(PATH_REFUSED.to_string()));
        }
        let Some(phone_path) = line.strip_prefix("package:") else {
            bad_lines = bad_lines.saturating_add(1);
            continue;
        };
        let Some(file_name) = validate_apk_path(phone_path) else {
            bad_lines = bad_lines.saturating_add(1);
            continue;
        };
        if !seen_lower.insert(file_name.to_ascii_lowercase()) {
            case_collision = true;
            continue;
        }
        files.push(ApkPath {
            phone_path: phone_path.to_string(),
            file_name: file_name.to_string(),
        });
    }

    Ok(ParsedPaths {
        files,
        bad_lines,
        case_collision,
    })
}

/// Parses `versionCode` and `versionName` for `package` from `dumpsys package <package>`.
/// Anything that does not parse unambiguously stays `None`; `label` is always `None`.
pub fn parse_version(stdout: &[u8], package: &str) -> AppVersion {
    let text = String::from_utf8_lossy(stdout);
    let target_header = format!("Package [{package}]");
    let mut has_package_header = false;
    let mut in_hidden_system = false;
    let mut in_target = false;
    let mut version_code: Option<Option<i64>> = None;
    let mut version_name: Option<Option<String>> = None;

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed == "Hidden system packages:" {
            in_hidden_system = true;
            in_target = false;
            continue;
        }
        if !raw_line.starts_with(char::is_whitespace) && !trimmed.is_empty() {
            in_hidden_system = false;
            in_target = false;
            continue;
        }
        if in_hidden_system {
            continue;
        }
        if trimmed.starts_with("Package [") {
            has_package_header = true;
            in_target = trimmed.starts_with(&target_header)
                && matches!(
                    trimmed.as_bytes().get(target_header.len()),
                    None | Some(b' ') | Some(b'\t') | Some(b':')
                );
            continue;
        }
        if !in_target {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("versionCode=") {
            let parsed = parse_version_code_value(rest);
            version_code = match version_code {
                None => Some(parsed),
                Some(prev) if prev == parsed => Some(prev),
                Some(_) => Some(None),
            };
        } else if let Some(rest) = trimmed.strip_prefix("versionName=") {
            let parsed = parse_version_name_value(rest);
            version_name = match version_name {
                None => Some(parsed),
                Some(prev) if prev == parsed => Some(prev),
                Some(_) => Some(None),
            };
        }
    }

    if !has_package_header {
        return AppVersion::default();
    }

    AppVersion {
        version_code: version_code.flatten(),
        version_name: version_name.flatten(),
        label: None,
    }
}

/// Checks whether `<app_dir>/app.json` already matches the phone's file names, sizes and
/// `versionCode`, and whether every listed file exists as a regular file of the right size.
pub fn is_already_saved(
    app_dir: &Path,
    package: &str,
    expected_files: &[(String, u64)],
    expected_version_code: Option<i64>,
) -> bool {
    if expected_files.is_empty() {
        return false;
    }
    let Some(manifest) = read_app_manifest(&app_dir.join(APP_JSON)) else {
        return false;
    };
    if manifest.package != package || manifest.version_code != expected_version_code {
        return false;
    }
    if manifest.files.len() != expected_files.len() {
        return false;
    }

    let mut expected: HashMap<&str, u64> = HashMap::with_capacity(expected_files.len());
    for (name, size) in expected_files {
        if !is_valid_apk_name(name) {
            return false;
        }
        expected.insert(name.as_str(), *size);
    }

    let mut seen_lower = HashSet::with_capacity(manifest.files.len());
    for entry in &manifest.files {
        if !is_valid_apk_name(&entry.name) || !is_hex_sha256(&entry.sha256) {
            return false;
        }
        if !seen_lower.insert(entry.name.to_ascii_lowercase()) {
            return false;
        }
        if expected.get(entry.name.as_str()) != Some(&entry.size) {
            return false;
        }
        let file_path = app_dir.join(&entry.name);
        let ok = fs::symlink_metadata(&file_path)
            .is_ok_and(|m| m.is_file() && !m.file_type().is_symlink() && m.len() == entry.size);
        if !ok {
            return false;
        }
    }
    true
}

/// Validates an Android package name: `[A-Za-z0-9_.]+`, starting with an ASCII letter,
/// containing at least one dot, without `..`, trailing dots, or Windows reserved stems.
pub fn is_valid_package_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_PACKAGE_LEN {
        return false;
    }
    if !bytes[0].is_ascii_alphabetic() {
        return false;
    }
    if !name.contains('.') || name.ends_with('.') || name.contains("..") {
        return false;
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'.')
    {
        return false;
    }
    !is_windows_reserved(name)
}

/// Validates an APK file name derived from the last segment of a phone path.
pub fn is_valid_apk_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_APK_NAME_LEN {
        return false;
    }
    if !name.ends_with(".apk") || name == ".apk" || name.starts_with('.') || name.contains("..") {
        return false;
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'_' | b'.' | b'-'))
    {
        return false;
    }
    !is_windows_reserved(name)
}

fn validate_apk_path(path: &str) -> Option<&str> {
    if path.is_empty() || path.len() > MAX_PATH {
        return None;
    }
    if !path.starts_with('/') || path.ends_with('/') {
        return None;
    }
    if path.contains("..") || path.contains('\\') || path.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    if !path.ends_with(".apk") {
        return None;
    }
    let file_name = path.rsplit('/').next()?;
    if !is_valid_apk_name(file_name) {
        return None;
    }
    Some(file_name)
}

fn is_windows_reserved(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_lowercase();
    RESERVED_STEMS.contains(&stem.as_str())
}

fn is_hex_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn strip_cr(bytes: &[u8]) -> &[u8] {
    bytes.strip_suffix(b"\r").unwrap_or(bytes)
}

fn is_pm_error_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.starts_with("error:")
        || lower.starts_with("error ")
        || lower.contains("exception")
        || lower.contains("[error]")
        || lower.contains("can't find service")
        || lower.contains("permission denied")
        || lower.contains("failure")
}

fn check_list_output(out: &ShellOutput) -> crate::adb::Result<()> {
    if out.status != 0 || has_error_stderr(&out.stderr) {
        return Err(Error::Refused(LIST_REFUSED.to_string()));
    }
    Ok(())
}

fn has_error_stderr(stderr: &[u8]) -> bool {
    let lower = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    lower.contains("error")
        || lower.contains("exception")
        || lower.contains("permission denied")
        || lower.contains("can't find service")
        || lower.contains("failure")
        || lower.contains("not found")
        || lower.contains("killed")
        || lower.contains("aborted")
}

fn parse_version_code_value(rest: &str) -> Option<i64> {
    let token = rest.split_whitespace().next()?;
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    token.parse::<i64>().ok()
}

fn parse_version_name_value(rest: &str) -> Option<String> {
    let value = rest.trim();
    if value.is_empty() || value == "null" || value.len() > MAX_VERSION_NAME_LEN {
        return None;
    }
    if value.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    Some(value.to_string())
}

fn read_app_manifest(path: &Path) -> Option<AppManifest> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > MAX_APP_JSON_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[allow(clippy::too_many_arguments)]
fn save_one_app(
    server: &Server,
    serial: &str,
    folder: &Path,
    stamp: &str,
    parts: &mut Parts,
    sync: &mut Option<Sync>,
    package: &str,
    bad_path_lines: &mut usize,
) -> Result<AppResult> {
    let parsed = match lookup_paths(server, serial, package)? {
        PathLookup::Found(parsed) => parsed,
        PathLookup::Removed => {
            return Ok(failed_app(package, REMOVED_REASON));
        }
        PathLookup::Refused(reason) => {
            return Ok(failed_app(package, &reason));
        }
    };

    *bad_path_lines = bad_path_lines.saturating_add(parsed.bad_lines);
    if parsed.case_collision {
        return Ok(failed_app(package, CASE_COLLISION_REASON));
    }
    if parsed.bad_lines > 0 {
        return Ok(failed_app(package, BAD_PATH_REASON));
    }
    if parsed.files.is_empty() {
        return Ok(failed_app(package, REMOVED_REASON));
    }

    let version = read_version(server, serial, package)?;
    let app_dir = folder.join(APPS_DIR).join(package);

    let initial_sizes = match phone_sizes(server, serial, &parsed.files)? {
        Some(sizes) => sizes,
        None => return Ok(failed_app(package, SIZE_READ_REASON)),
    };
    let expected_pairs: Vec<(String, u64)> = parsed
        .files
        .iter()
        .zip(&initial_sizes)
        .map(|(apk, &size)| (apk.file_name.clone(), size))
        .collect();

    let already_saved =
        if is_already_saved(&app_dir, package, &expected_pairs, version.version_code) {
            if version.version_code.is_some() {
                true
            } else {
                // Without a version code, equal sizes alone could miss a replaced installer.
                already_saved_sums_match(server, serial, &app_dir, &parsed.files, &initial_sizes)?
            }
        } else {
            false
        };
    if already_saved {
        return Ok(AppResult {
            package: package.to_string(),
            saved: true,
            already_saved: true,
            reason: None,
        });
    }

    let mut staged = Vec::new();
    let mut last_failure = String::from(CHANGED_REASON);
    for attempt in 0..MAX_FETCH_ATTEMPTS {
        server.check_stopped()?;
        let sizes = if attempt == 0 {
            initial_sizes.clone()
        } else {
            match phone_sizes(server, serial, &parsed.files)? {
                Some(sizes) => sizes,
                None => {
                    last_failure = SIZE_READ_REASON.to_string();
                    break;
                }
            }
        };
        match fetch_and_check_all(server, serial, parts, sync, &parsed.files, &sizes)? {
            FetchOutcome::Staged(files) => {
                staged = files;
                break;
            }
            FetchOutcome::Failed(reason) => {
                last_failure = reason;
                if last_failure != CHANGED_REASON {
                    break;
                }
            }
        }
    }

    if staged.len() != parsed.files.len() {
        for item in staged {
            let _ = parts.delete(&item.part);
        }
        return Ok(failed_app(package, &last_failure));
    }

    let manifest = AppManifest {
        package: package.to_string(),
        version_code: version.version_code,
        version_name: version.version_name,
        label: None,
        files: staged
            .iter()
            .map(|f| AppFile {
                name: f.name.clone(),
                size: f.size,
                sha256: f.sha256.clone(),
            })
            .collect(),
    };
    let manifest_part = write_manifest_part(parts, &manifest)?;

    // Check before touching Apps/<package>/ so a stop leaves the previous copy untouched.
    if let Err(err) = server.check_stopped() {
        let _ = parts.delete(&manifest_part);
        for item in staged {
            let _ = parts.delete(&item.part);
        }
        return Err(err.into());
    }

    if let Err(err) = move_previous_app_away(folder, stamp, &app_dir, package) {
        let _ = parts.delete(&manifest_part);
        for item in staged {
            let _ = parts.delete(&item.part);
        }
        return Err(err);
    }

    for (idx, item) in staged.iter().enumerate() {
        let target = app_dir.join(&item.name);
        let older_local = format!("{APPS_DIR}/{package}/{}", item.name);
        if let Err(err) = put_in_place(folder, stamp, &older_local, &item.part, &target) {
            let _ = parts.delete(&manifest_part);
            for rest in &staged[idx..] {
                let _ = parts.delete(&rest.part);
            }
            return Err(safe_io_error(err, PLACE_APK_REASON));
        }
        parts.placed(&item.part);
    }
    let manifest_target = app_dir.join(APP_JSON);
    let manifest_older = format!("{APPS_DIR}/{package}/{APP_JSON}");
    if let Err(err) = put_in_place(
        folder,
        stamp,
        &manifest_older,
        &manifest_part,
        &manifest_target,
    ) {
        let _ = parts.delete(&manifest_part);
        return Err(safe_io_error(err, PLACE_MANIFEST_REASON));
    }
    parts.placed(&manifest_part);

    Ok(AppResult {
        package: package.to_string(),
        saved: true,
        already_saved: false,
        reason: None,
    })
}

fn already_saved_sums_match(
    server: &Server,
    serial: &str,
    app_dir: &Path,
    files: &[ApkPath],
    sizes: &[u64],
) -> crate::adb::Result<bool> {
    let Some(manifest) = read_app_manifest(&app_dir.join(APP_JSON)) else {
        return Ok(false);
    };
    let saved_sums: HashMap<String, String> = manifest
        .files
        .into_iter()
        .map(|entry| (entry.name, entry.sha256.to_ascii_lowercase()))
        .collect();
    let Some(sums) = phone_sums(server, serial, files, sizes)? else {
        return Ok(false);
    };
    if sums.len() != files.len() {
        return Ok(false);
    }
    for (apk, maybe_sum) in files.iter().zip(sums) {
        let Some(phone_sum) = maybe_sum else {
            return Ok(false);
        };
        let Some(saved_sum) = saved_sums.get(apk.file_name.as_str()) else {
            return Ok(false);
        };
        if phone_sum != *saved_sum {
            return Ok(false);
        }
    }
    Ok(true)
}

fn move_previous_app_away(folder: &Path, stamp: &str, app_dir: &Path, package: &str) -> Result<()> {
    let meta = match fs::symlink_metadata(app_dir) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(safe_io_error(e.into(), MOVE_OLD_REASON)),
    };
    if !meta.is_dir() {
        let older_local = format!("{APPS_DIR}/{package}");
        return move_entry_to_older(folder, stamp, &older_local, app_dir)
            .map_err(|err| safe_io_error(err, MOVE_OLD_REASON));
    }

    // Move app.json first so an interruption never leaves an old manifest describing new files.
    let manifest_path = app_dir.join(APP_JSON);
    match fs::symlink_metadata(&manifest_path) {
        Ok(_) => {
            let older_local = format!("{APPS_DIR}/{package}/{APP_JSON}");
            move_entry_to_older(folder, stamp, &older_local, &manifest_path)
                .map_err(|err| safe_io_error(err, MOVE_OLD_REASON))?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(safe_io_error(e.into(), MOVE_OLD_REASON)),
    }

    let entries = fs::read_dir(app_dir).map_err(|e| safe_io_error(e.into(), MOVE_OLD_REASON))?;
    let mut others = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| safe_io_error(e.into(), MOVE_OLD_REASON))?;
        others.push((entry.file_name(), entry.path()));
    }
    others.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, path) in others {
        let name_str = name
            .to_str()
            .ok_or_else(|| anyhow::anyhow!(MOVE_OLD_REASON))?;
        let older_local = format!("{APPS_DIR}/{package}/{name_str}");
        move_entry_to_older(folder, stamp, &older_local, &path)
            .map_err(|err| safe_io_error(err, MOVE_OLD_REASON))?;
    }
    Ok(())
}

fn move_entry_to_older(folder: &Path, stamp: &str, older_local: &str, src: &Path) -> Result<()> {
    let old = free_older_path(folder, stamp, older_local)?;
    let old_parent = old.parent().context("no parent folder for older copy")?;
    fs::create_dir_all(old_parent)?;
    fs::rename(src, &old)?;
    Ok(())
}

/// Drops intermediate error texts that may hold paths or package names while keeping
/// the underlying `io::Error` (e.g. disk full or permission denied) as the source.
fn safe_io_error(err: anyhow::Error, message: &'static str) -> anyhow::Error {
    let io_cause = err.chain().find_map(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .map(|io_err| match io_err.raw_os_error() {
                Some(code) => io::Error::from_raw_os_error(code),
                None => io::Error::from(io_err.kind()),
            })
    });
    match io_cause {
        Some(io_err) => anyhow::Error::new(io_err).context(message),
        None => anyhow::anyhow!(message),
    }
}

fn lookup_paths(server: &Server, serial: &str, package: &str) -> crate::adb::Result<PathLookup> {
    let mut cmd = b"pm path --user 0 ".to_vec();
    cmd.extend(quote(package.as_bytes()));
    let out = server.shell(serial, &cmd, server.command_quiet_limit())?;
    let stdout_empty = out.stdout.iter().all(|b| b.is_ascii_whitespace());
    let stderr_lower = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
    if stdout_empty && stderr_lower.contains("unknown package") {
        return Ok(PathLookup::Removed);
    }
    if out.status != 0 {
        if stdout_empty && stderr_lower.trim().is_empty() {
            return Ok(PathLookup::Removed);
        }
        return Ok(PathLookup::Refused(PATH_REFUSED.to_string()));
    }
    if has_error_stderr(&out.stderr) {
        return Ok(PathLookup::Refused(PATH_REFUSED.to_string()));
    }
    if stdout_empty {
        return Ok(if stderr_lower.trim().is_empty() {
            PathLookup::Removed
        } else {
            PathLookup::Refused(PATH_REFUSED.to_string())
        });
    }
    match parse_package_paths(&out.stdout) {
        Ok(parsed) => Ok(PathLookup::Found(parsed)),
        Err(Error::Refused(reason)) => Ok(PathLookup::Refused(reason)),
        Err(err) => Err(err),
    }
}

fn read_version(server: &Server, serial: &str, package: &str) -> crate::adb::Result<AppVersion> {
    let mut cmd = b"dumpsys package ".to_vec();
    cmd.extend(quote(package.as_bytes()));
    let out = match server.shell(serial, &cmd, server.command_quiet_limit()) {
        Ok(out) => out,
        Err(Error::Refused(_)) => return Ok(AppVersion::default()),
        Err(err) => return Err(err),
    };
    if out.status != 0 {
        return Ok(AppVersion::default());
    }
    Ok(parse_version(&out.stdout, package))
}

fn phone_sizes(
    server: &Server,
    serial: &str,
    files: &[ApkPath],
) -> crate::adb::Result<Option<Vec<u64>>> {
    let mut sizes = Vec::with_capacity(files.len());
    let mut rest = files;
    while !rest.is_empty() {
        server.check_stopped()?;
        let (cmd, count, _) = build_batched_command(
            rest,
            &[],
            b"; do stat -c '%s' \"$f\" || echo unreadable; done",
        );
        let out = match server.shell(serial, &cmd, server.command_quiet_limit()) {
            Ok(out) => out,
            Err(Error::Refused(_)) => return Ok(None),
            Err(err) => return Err(err),
        };
        if out.status != 0 {
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let lines: Vec<&str> = text.lines().collect();
        if lines.len() != count {
            return Ok(None);
        }
        for line in lines {
            let trimmed = line.trim();
            if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
                return Ok(None);
            }
            let Ok(size) = trimmed.parse::<u64>() else {
                return Ok(None);
            };
            sizes.push(size);
        }
        rest = &rest[count..];
    }
    Ok(Some(sizes))
}

fn phone_sums(
    server: &Server,
    serial: &str,
    files: &[ApkPath],
    sizes: &[u64],
) -> crate::adb::Result<Option<Vec<Option<String>>>> {
    let mut sums = Vec::with_capacity(files.len());
    let mut rest_files = files;
    let mut rest_sizes = sizes;
    while !rest_files.is_empty() {
        server.check_stopped()?;
        let (cmd, count, largest) = build_batched_command(
            rest_files,
            rest_sizes,
            b"; do sha256sum < \"$f\" || echo unreadable; done",
        );
        let out = match server.shell(serial, &cmd, server.checksum_quiet_limit(largest)) {
            Ok(out) => out,
            Err(Error::Refused(_)) => return Ok(None),
            Err(err) => return Err(err),
        };
        if out.status != 0 {
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let lines: Vec<&str> = text.lines().collect();
        if lines.len() != count {
            return Ok(None);
        }
        for line in lines {
            let token = line.split_whitespace().next().unwrap_or("");
            if is_hex_sha256(token) {
                sums.push(Some(token.to_ascii_lowercase()));
            } else {
                sums.push(None);
            }
        }
        rest_files = &rest_files[count..];
        rest_sizes = &rest_sizes[count..];
    }
    Ok(Some(sums))
}

fn build_batched_command(files: &[ApkPath], sizes: &[u64], suffix: &[u8]) -> (Vec<u8>, usize, u64) {
    let mut command = b"for f in".to_vec();
    let mut count = 0usize;
    let mut largest = 0u64;
    for (idx, file) in files.iter().enumerate() {
        let word = quote(file.phone_path.as_bytes());
        let next_len = command
            .len()
            .saturating_add(1)
            .saturating_add(word.len())
            .saturating_add(suffix.len());
        if count > 0 && next_len > MAX_COMMAND {
            break;
        }
        command.push(b' ');
        command.extend(word);
        if let Some(&size) = sizes.get(idx) {
            largest = largest.max(size);
        }
        count += 1;
    }
    command.extend_from_slice(suffix);
    (command, count, largest)
}

fn fetch_and_check_all(
    server: &Server,
    serial: &str,
    parts: &mut Parts,
    sync: &mut Option<Sync>,
    files: &[ApkPath],
    expected_sizes: &[u64],
) -> Result<FetchOutcome> {
    let mut staged: Vec<StagedFile> = Vec::with_capacity(files.len());
    for (apk, &expected_size) in files.iter().zip(expected_sizes) {
        server.check_stopped()?;
        let (part, out) = parts.create().map_err(Error::Local)?;
        match pull_apk(server, serial, sync, &apk.phone_path, out) {
            Ok((sha256, size)) => {
                if size != expected_size {
                    let _ = parts.delete(&part);
                    for item in staged {
                        let _ = parts.delete(&item.part);
                    }
                    return Ok(FetchOutcome::Failed(CHANGED_REASON.to_string()));
                }
                staged.push(StagedFile {
                    name: apk.file_name.clone(),
                    part,
                    size,
                    sha256,
                });
            }
            Err(Error::Refused(_)) => {
                *sync = None;
                let _ = parts.delete(&part);
                for item in staged {
                    let _ = parts.delete(&item.part);
                }
                return Ok(FetchOutcome::Failed(COPY_REFUSED_REASON.to_string()));
            }
            Err(err) => {
                *sync = None;
                let _ = parts.delete(&part);
                for item in staged {
                    let _ = parts.delete(&item.part);
                }
                return Err(err.into());
            }
        }
    }

    let sums = match phone_sums(server, serial, files, expected_sizes)? {
        Some(sums) => sums,
        None => {
            for item in staged {
                let _ = parts.delete(&item.part);
            }
            return Ok(FetchOutcome::Failed(CHECK_REFUSED_REASON.to_string()));
        }
    };
    let mut failure = None;
    for (item, expected_sum) in staged.iter().zip(sums) {
        match expected_sum {
            Some(sum) if sum == item.sha256 => continue,
            Some(_) => {
                failure = Some(CHANGED_REASON);
                break;
            }
            None => {
                failure = Some(CHECK_REFUSED_REASON);
                break;
            }
        }
    }
    if let Some(reason) = failure {
        for item in staged {
            let _ = parts.delete(&item.part);
        }
        return Ok(FetchOutcome::Failed(reason.to_string()));
    }

    Ok(FetchOutcome::Staged(staged))
}

fn pull_apk(
    server: &Server,
    serial: &str,
    sync: &mut Option<Sync>,
    phone_path: &str,
    mut out: File,
) -> crate::adb::Result<(String, u64)> {
    let mut hash = Sha256::new();
    let mut size = 0u64;
    let active_sync = match sync {
        Some(existing) => existing,
        None => sync.insert(server.sync(serial)?),
    };
    active_sync.receive(phone_path.as_bytes(), |piece| {
        hash.update(piece);
        out.write_all(piece)?;
        size = size
            .checked_add(piece.len() as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "file size overflow"))?;
        Ok(())
    })?;
    out.sync_data().map_err(Error::Local)?;
    // Close before renaming so Windows allows moving the finished file into place.
    drop(out);
    Ok((format!("{:x}", hash.finalize()), size))
}

fn write_manifest_part(parts: &mut Parts, manifest: &AppManifest) -> Result<PathBuf> {
    let (part, file) = parts.create()?;
    let bytes = serde_json::to_vec_pretty(manifest)?;
    let mut writer = BufWriter::new(file);
    writer.write_all(&bytes)?;
    writer.flush()?;
    let file = writer
        .into_inner()
        .map_err(|e| e.into_error())
        .context("could not finish writing app.json")?;
    file.sync_data()?;
    drop(file);
    Ok(part)
}

fn failed_app(package: &str, reason: &str) -> AppResult {
    AppResult {
        package: package.to_string(),
        saved: false,
        already_saved: false,
        reason: Some(reason.to_string()),
    }
}

fn push_counted(problems: &mut Vec<String>, count: usize, one: &str, many: &str) {
    match count {
        0 => {}
        1 => problems.push(one.to_string()),
        n => problems.push(format!("{n} {many}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;

    enum MockReply {
        Shell {
            stdout: Vec<u8>,
            stderr: Vec<u8>,
            status: u8,
            send_exit: bool,
        },
        SyncFiles(HashMap<String, Result<Vec<u8>, String>>),
    }

    type MockHandler = Arc<dyn Fn(&str) -> MockReply + Send + std::marker::Sync + 'static>;

    fn start_mock_adb(handler: MockHandler) -> (SocketAddr, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            for incoming in listener.incoming() {
                let Ok(mut stream) = incoming else {
                    break;
                };
                let handler = Arc::clone(&handler);
                thread::spawn(move || {
                    let _ = handle_mock_connection(&mut stream, &handler);
                });
            }
        });
        (addr, handle)
    }

    fn handle_mock_connection(stream: &mut TcpStream, handler: &MockHandler) -> io::Result<()> {
        let transport = read_adb_request(stream)?;
        if transport == "SHUTDOWN" {
            return Ok(());
        }
        stream.write_all(b"OKAY")?;
        let service = read_adb_request(stream)?;
        if service == "sync:" {
            stream.write_all(b"OKAY")?;
            let MockReply::SyncFiles(files) = handler("sync:") else {
                return Ok(());
            };
            loop {
                let mut cmd = [0u8; 4];
                if stream.read_exact(&mut cmd).is_err() {
                    break;
                }
                if &cmd != b"RECV" {
                    break;
                }
                let mut len_buf = [0u8; 4];
                stream.read_exact(&mut len_buf)?;
                let len = u32::from_le_bytes(len_buf) as usize;
                let mut path_buf = vec![0u8; len];
                stream.read_exact(&mut path_buf)?;
                let path = String::from_utf8_lossy(&path_buf).into_owned();
                match files.get(&path) {
                    Some(Ok(bytes)) => {
                        for chunk in bytes.chunks(16 * 1024) {
                            stream.write_all(b"DATA")?;
                            stream.write_all(&(chunk.len() as u32).to_le_bytes())?;
                            stream.write_all(chunk)?;
                        }
                        stream.write_all(b"DONE\0\0\0\0")?;
                    }
                    Some(Err(msg)) => {
                        let raw = msg.as_bytes();
                        stream.write_all(b"FAIL")?;
                        stream.write_all(&(raw.len() as u32).to_le_bytes())?;
                        stream.write_all(raw)?;
                    }
                    None => {
                        let msg = b"No such file";
                        stream.write_all(b"FAIL")?;
                        stream.write_all(&(msg.len() as u32).to_le_bytes())?;
                        stream.write_all(msg)?;
                    }
                }
            }
            return Ok(());
        }

        let cmd = service.strip_prefix("shell,v2,raw:").unwrap_or(&service);
        stream.write_all(b"OKAY")?;
        if let MockReply::Shell {
            stdout,
            stderr,
            status,
            send_exit,
        } = handler(cmd)
        {
            if !stdout.is_empty() {
                write_shell_frame(stream, 1, &stdout)?;
            }
            if !stderr.is_empty() {
                write_shell_frame(stream, 2, &stderr)?;
            }
            if send_exit {
                write_shell_frame(stream, 3, &[status])?;
            }
        }
        Ok(())
    }

    fn read_adb_request(stream: &mut TcpStream) -> io::Result<String> {
        let mut size_buf = [0u8; 4];
        stream.read_exact(&mut size_buf)?;
        let size = usize::from_str_radix(std::str::from_utf8(&size_buf).unwrap(), 16).unwrap();
        let mut body = vec![0u8; size];
        stream.read_exact(&mut body)?;
        Ok(String::from_utf8_lossy(&body).into_owned())
    }

    fn write_shell_frame(stream: &mut TcpStream, id: u8, payload: &[u8]) -> io::Result<()> {
        stream.write_all(&[id])?;
        stream.write_all(&(payload.len() as u32).to_le_bytes())?;
        stream.write_all(payload)?;
        stream.flush()
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    #[test]
    fn validates_package_names_and_counts_bad_lines() {
        let raw = concat!(
            "package:com.example.alpha\n",
            "package:org.beta_2.App\r\n",
            "package:com.example.alpha\n",
            "package:1com.bad\n",
            "package:nodot\n",
            "package:com..bad\n",
            "package:com.bad.\n",
            "package:com.bad/slash\n",
            "package:com.bad name\n",
            "package:nul.reserved\n",
            "not a package line\n",
            "\n",
        )
        .as_bytes();
        let mut with_invalid_utf8 = raw.to_vec();
        with_invalid_utf8.extend_from_slice(b"package:\xff\xfe\n");

        let parsed = parse_package_list(&with_invalid_utf8).unwrap();
        assert_eq!(parsed.packages, vec!["com.example.alpha", "org.beta_2.App"]);
        assert_eq!(parsed.bad_lines, 9);
    }

    #[test]
    fn refuses_error_text_in_package_list() {
        let stdout_err = parse_package_list(b"Error: Could not access the Package Manager.\n");
        assert!(matches!(stdout_err, Err(Error::Refused(msg)) if msg == LIST_REFUSED));

        let exception_err = parse_package_list(
            b"package:com.example.one\njava.lang.SecurityException: Permission Denial\n",
        );
        assert!(matches!(exception_err, Err(Error::Refused(msg)) if msg == LIST_REFUSED));

        let bad_status = ShellOutput {
            stdout: b"package:com.example.one\n".to_vec(),
            stderr: Vec::new(),
            status: 1,
        };
        assert!(matches!(
            check_list_output(&bad_status),
            Err(Error::Refused(msg)) if msg == LIST_REFUSED
        ));

        let stderr_err = ShellOutput {
            stdout: Vec::new(),
            stderr: b"Exception occurred while executing 'list'\n".to_vec(),
            status: 0,
        };
        assert!(matches!(
            check_list_output(&stderr_err),
            Err(Error::Refused(msg)) if msg == LIST_REFUSED
        ));
    }

    #[test]
    fn parses_single_and_split_package_paths_and_counts_bad_lines() {
        let single =
            parse_package_paths(b"package:/data/app/~~a==/com.one-b==/base.apk\n").unwrap();
        assert_eq!(single.bad_lines, 0);
        assert!(!single.case_collision);
        assert_eq!(
            single.files,
            vec![ApkPath {
                phone_path: "/data/app/~~a==/com.one-b==/base.apk".into(),
                file_name: "base.apk".into(),
            }]
        );

        let split = parse_package_paths(
            concat!(
                "package:/data/app/~~a==/com.two-b==/base.apk\n",
                "package:/data/app/~~a==/com.two-b==/split_config.arm64_v8a.apk\r\n",
                "package:/data/app/~~a==/com.two-b==/split_en-US.apk\n",
            )
            .as_bytes(),
        )
        .unwrap();
        assert_eq!(split.bad_lines, 0);
        assert!(!split.case_collision);
        assert_eq!(split.files.len(), 3);
        assert_eq!(split.files[1].file_name, "split_config.arm64_v8a.apk");
        assert_eq!(split.files[2].file_name, "split_en-US.apk");

        let bad = concat!(
            "package:/data/app/pkg/base.apk\n",
            "package:relative/base.apk\n",
            "package:/data/app/../evil.apk\n",
            "package:/data/app/pkg/notapk.txt\n",
            "package:/data/app/pkg/bad name.apk\n",
            "package:/data/app/pkg/con.apk\n",
            "package:/data/app/pkg/.hidden.apk\n",
            "garbage\n",
        )
        .as_bytes();
        let parsed = parse_package_paths(bad).unwrap();
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(parsed.bad_lines, 7);
        assert!(!parsed.case_collision);
    }

    #[test]
    fn refuses_apk_names_differing_only_in_case() {
        let raw = concat!(
            "package:/data/app/pkg/Base.apk\n",
            "package:/data/app/pkg/base.apk\n",
        )
        .as_bytes();
        let parsed = parse_package_paths(raw).unwrap();
        assert!(parsed.case_collision);
        assert_eq!(parsed.bad_lines, 0);
    }

    #[test]
    fn parses_version_strictly_and_leaves_unparseable_as_null() {
        let dumpsys = concat!(
            "Packages:\n",
            "  Package [com.other.app] (111):\n",
            "    versionCode=999 minSdk=21 targetSdk=33\n",
            "    versionName=9.9.9\n",
            "  Package [com.example.app] (222):\n",
            "    versionCode=1234 minSdk=26 targetSdk=34\n",
            "    versionName=2.4.1-beta\n",
            "Hidden system packages:\n",
            "  Package [com.example.app] (333):\n",
            "    versionCode=1 minSdk=21 targetSdk=28\n",
            "    versionName=0.1\n",
        )
        .as_bytes();
        assert_eq!(
            parse_version(dumpsys, "com.example.app"),
            AppVersion {
                version_code: Some(1234),
                version_name: Some("2.4.1-beta".into()),
                label: None,
            }
        );

        let bad_values = concat!(
            "Packages:\n",
            "  Package [com.example.app] (222):\n",
            "    versionCode=12abc minSdk=26 targetSdk=34\n",
            "    versionName=null\n",
        )
        .as_bytes();
        assert_eq!(
            parse_version(bad_values, "com.example.app"),
            AppVersion::default()
        );

        let negative = concat!(
            "Packages:\n",
            "  Package [com.example.app] (222):\n",
            "    versionCode=-5 minSdk=26\n",
            "    versionName=   \n",
        )
        .as_bytes();
        assert_eq!(
            parse_version(negative, "com.example.app"),
            AppVersion::default()
        );

        let overflow = concat!(
            "Packages:\n",
            "  Package [com.example.app] (222):\n",
            "    versionCode=999999999999999999999999999 minSdk=26\n",
            "    versionName=1.0\n",
        )
        .as_bytes();
        assert_eq!(
            parse_version(overflow, "com.example.app"),
            AppVersion {
                version_code: None,
                version_name: Some("1.0".into()),
                label: None,
            }
        );

        let conflicting = concat!(
            "Packages:\n",
            "  Package [com.example.app] (222):\n",
            "    versionCode=10 minSdk=26\n",
            "    versionCode=11 minSdk=26\n",
            "    versionName=1.0\n",
            "    versionName=1.1\n",
        )
        .as_bytes();
        assert_eq!(
            parse_version(conflicting, "com.example.app"),
            AppVersion::default()
        );

        assert_eq!(
            parse_version(
                b"Unable to find package: com.example.app\n",
                "com.example.app"
            ),
            AppVersion::default()
        );

        let control = b"Packages:\n  Package [com.example.app] (222):\n    versionCode=5\n    versionName=1.0\x00bad\n";
        assert_eq!(
            parse_version(control, "com.example.app"),
            AppVersion {
                version_code: Some(5),
                version_name: None,
                label: None,
            }
        );
    }

    #[test]
    fn already_saved_checks_names_sizes_version_and_files_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("Apps/com.example.app");
        fs::create_dir_all(&app_dir).unwrap();
        let base = b"invented-base-apk";
        let split = b"invented-split-apk-bytes";
        fs::write(app_dir.join("base.apk"), base).unwrap();
        fs::write(app_dir.join("split_en.apk"), split).unwrap();

        let manifest = AppManifest {
            package: "com.example.app".into(),
            version_code: Some(42),
            version_name: Some("4.2".into()),
            label: None,
            files: vec![
                AppFile {
                    name: "base.apk".into(),
                    size: base.len() as u64,
                    sha256: sha256_hex(base),
                },
                AppFile {
                    name: "split_en.apk".into(),
                    size: split.len() as u64,
                    sha256: sha256_hex(split),
                },
            ],
        };
        fs::write(
            app_dir.join(APP_JSON),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let expected = vec![
            ("split_en.apk".to_string(), split.len() as u64),
            ("base.apk".to_string(), base.len() as u64),
        ];
        assert!(is_already_saved(
            &app_dir,
            "com.example.app",
            &expected,
            Some(42)
        ));

        // Wrong versionCode.
        assert!(!is_already_saved(
            &app_dir,
            "com.example.app",
            &expected,
            Some(43)
        ));
        assert!(!is_already_saved(
            &app_dir,
            "com.example.app",
            &expected,
            None
        ));

        // Wrong size reported by the phone.
        let wrong_size = vec![
            ("split_en.apk".to_string(), split.len() as u64 + 1),
            ("base.apk".to_string(), base.len() as u64),
        ];
        assert!(!is_already_saved(
            &app_dir,
            "com.example.app",
            &wrong_size,
            Some(42)
        ));

        // The phone has one more installer than the saved copy: an app is only whole with all of them.
        let mut one_more = expected.clone();
        one_more.push(("split_hdpi.apk".to_string(), 7));
        assert!(!is_already_saved(
            &app_dir,
            "com.example.app",
            &one_more,
            Some(42)
        ));

        // The saved copy belongs to another app.
        assert!(!is_already_saved(
            &app_dir,
            "com.example.other",
            &expected,
            Some(42)
        ));

        // Missing file on disk.
        fs::remove_file(app_dir.join("split_en.apk")).unwrap();
        assert!(!is_already_saved(
            &app_dir,
            "com.example.app",
            &expected,
            Some(42)
        ));

        // Wrong file size on disk.
        fs::write(app_dir.join("split_en.apk"), b"short").unwrap();
        assert!(!is_already_saved(
            &app_dir,
            "com.example.app",
            &expected,
            Some(42)
        ));

        // Wrong size in app.json itself.
        let mut bad_manifest = manifest.clone();
        bad_manifest.files[0].size += 1;
        fs::write(app_dir.join("split_en.apk"), split).unwrap();
        fs::write(
            app_dir.join(APP_JSON),
            serde_json::to_vec_pretty(&bad_manifest).unwrap(),
        )
        .unwrap();
        assert!(!is_already_saved(
            &app_dir,
            "com.example.app",
            &expected,
            Some(42)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn already_saved_rejects_symlink_file() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("Apps/com.example.link");
        fs::create_dir_all(&app_dir).unwrap();
        let target = dir.path().join("real.apk");
        let bytes = b"fake-apk";
        fs::write(&target, bytes).unwrap();
        symlink(&target, app_dir.join("base.apk")).unwrap();

        let manifest = AppManifest {
            package: "com.example.link".into(),
            version_code: Some(1),
            version_name: Some("1.0".into()),
            label: None,
            files: vec![AppFile {
                name: "base.apk".into(),
                size: bytes.len() as u64,
                sha256: sha256_hex(bytes),
            }],
        };
        fs::write(
            app_dir.join(APP_JSON),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let expected = vec![("base.apk".to_string(), bytes.len() as u64)];
        assert!(!is_already_saved(
            &app_dir,
            "com.example.link",
            &expected,
            Some(1)
        ));
    }

    #[test]
    fn list_packages_refuses_missing_end_status_and_error_text() {
        let dir = tempfile::tempdir().unwrap();
        let (addr_eof, _h1) = start_mock_adb(Arc::new(|_| MockReply::Shell {
            stdout: b"package:com.example.one\n".to_vec(),
            stderr: Vec::new(),
            status: 0,
            send_exit: false,
        }));
        let server_eof = Server::new(addr_eof).with_command_quiet_limit(Duration::from_secs(2));
        let err = list_packages(&server_eof, "FAKE").unwrap_err();
        assert!(matches!(&err, Error::Lost(e) if e.kind() == io::ErrorKind::UnexpectedEof));
        assert!(err.to_string().contains("lost the connection"));
        assert!(save_apps(&server_eof, "FAKE", dir.path(), "100").is_err());

        let (addr_err, _h2) = start_mock_adb(Arc::new(|_| MockReply::Shell {
            stdout: b"Error: package manager died\n".to_vec(),
            stderr: Vec::new(),
            status: 0,
            send_exit: true,
        }));
        let server_err = Server::new(addr_err).with_command_quiet_limit(Duration::from_secs(2));
        let err = list_packages(&server_err, "FAKE").unwrap_err();
        assert!(matches!(err, Error::Refused(msg) if msg == LIST_REFUSED));
        let report = save_apps(&server_err, "FAKE", dir.path(), "100").unwrap();
        assert_eq!(report.refused.as_deref(), Some(LIST_REFUSED));
        assert!(report.apps.is_empty());

        let (addr_status, _h3) = start_mock_adb(Arc::new(|_| MockReply::Shell {
            stdout: b"package:com.example.one\n".to_vec(),
            stderr: Vec::new(),
            status: 2,
            send_exit: true,
        }));
        let server_status =
            Server::new(addr_status).with_command_quiet_limit(Duration::from_secs(2));
        let err = list_packages(&server_status, "FAKE").unwrap_err();
        assert!(matches!(err, Error::Refused(msg) if msg == LIST_REFUSED));
    }

    #[test]
    fn save_apps_saves_splits_skips_already_saved_handles_missing_and_protects_old_copy() {
        let dir = tempfile::tempdir().unwrap();
        let pulls = Arc::new(Mutex::new(Vec::<String>::new()));
        let pulls_ref = Arc::clone(&pulls);
        let fail_split = Arc::new(AtomicBool::new(false));
        let fail_split_ref = Arc::clone(&fail_split);
        let version_two = Arc::new(AtomicBool::new(false));
        let version_two_ref = Arc::clone(&version_two);

        let base_v1 = b"base-v1-bytes".to_vec();
        let split_v1 = b"split-v1-bytes".to_vec();
        let base_v2 = b"base-v2-longer-bytes".to_vec();
        let split_v2 = b"split-v2-bytes".to_vec();
        let base_v1_ref = base_v1.clone();
        let split_v1_ref = split_v1.clone();
        let base_v2_ref = base_v2.clone();
        let split_v2_ref = split_v2.clone();

        let (addr, _h) = start_mock_adb(Arc::new(move |cmd| {
            let v2 = version_two_ref.load(Ordering::Acquire);
            let fail = fail_split_ref.load(Ordering::Acquire);
            let (b, s, vc, vn) = if v2 {
                (&base_v2_ref, &split_v2_ref, 2, "2.0")
            } else {
                (&base_v1_ref, &split_v1_ref, 1, "1.0")
            };
            if cmd == "sync:" {
                pulls_ref.lock().unwrap().push("sync".into());
                let mut map = HashMap::new();
                map.insert("/data/app/one/base.apk".into(), Ok(b.clone()));
                map.insert(
                    "/data/app/one/split_en.apk".into(),
                    if fail {
                        Err("Permission denied".into())
                    } else {
                        Ok(s.clone())
                    },
                );
                return MockReply::SyncFiles(map);
            }
            if cmd == "pm list packages -3 --user 0" {
                return MockReply::Shell {
                    stdout: concat!(
                        "package:com.example.one\n",
                        "package:com.example.gone\n",
                        "package:badpkg\n",
                    )
                    .as_bytes()
                    .to_vec(),
                    stderr: Vec::new(),
                    status: 0,
                    send_exit: true,
                };
            }
            if cmd == "pm path --user 0 'com.example.one'" {
                return MockReply::Shell {
                    stdout: b"package:/data/app/one/base.apk\npackage:/data/app/one/split_en.apk\n"
                        .to_vec(),
                    stderr: Vec::new(),
                    status: 0,
                    send_exit: true,
                };
            }
            if cmd == "pm path --user 0 'com.example.gone'" {
                return MockReply::Shell {
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    status: 1,
                    send_exit: true,
                };
            }
            if cmd == "dumpsys package 'com.example.one'" {
                return MockReply::Shell {
                    stdout: format!(
                        "Packages:\n  Package [com.example.one] (abc):\n    versionCode={vc} minSdk=26\n    versionName={vn}\n"
                    )
                    .into_bytes(),
                    stderr: Vec::new(),
                    status: 0,
                    send_exit: true,
                };
            }
            if cmd.starts_with("for f in ") && cmd.contains("stat -c '%s'") {
                return MockReply::Shell {
                    stdout: format!("{}\n{}\n", b.len(), s.len()).into_bytes(),
                    stderr: Vec::new(),
                    status: 0,
                    send_exit: true,
                };
            }
            if cmd.starts_with("for f in ") && cmd.contains("sha256sum") {
                return MockReply::Shell {
                    stdout: format!("{}  -\n{}  -\n", sha256_hex(b), sha256_hex(s)).into_bytes(),
                    stderr: Vec::new(),
                    status: 0,
                    send_exit: true,
                };
            }
            panic!("unexpected command: {cmd}");
        }));

        let server = Server::new(addr).with_command_quiet_limit(Duration::from_secs(2));

        // Run 1: saves com.example.one, reports com.example.gone removed, counts bad line.
        let r1 = save_apps(&server, "FAKE", dir.path(), "100").unwrap();
        assert!(r1.refused.is_none());
        assert_eq!(r1.locked, vec!["com.example.one", "com.example.gone"]);
        assert_eq!(
            r1.problems,
            vec!["1 line in the app list could not be read and was skipped."]
        );
        assert_eq!(
            r1.apps,
            vec![
                AppResult {
                    package: "com.example.one".into(),
                    saved: true,
                    already_saved: false,
                    reason: None,
                },
                AppResult {
                    package: "com.example.gone".into(),
                    saved: false,
                    already_saved: false,
                    reason: Some(REMOVED_REASON.into()),
                },
            ]
        );
        assert_eq!(pulls.lock().unwrap().len(), 1);
        let one_dir = dir.path().join("Apps/com.example.one");
        assert_eq!(fs::read(one_dir.join("base.apk")).unwrap(), base_v1);
        assert_eq!(fs::read(one_dir.join("split_en.apk")).unwrap(), split_v1);
        let manifest_v1: AppManifest =
            serde_json::from_slice(&fs::read(one_dir.join(APP_JSON)).unwrap()).unwrap();
        assert_eq!(manifest_v1.version_code, Some(1));
        assert_eq!(manifest_v1.version_name.as_deref(), Some("1.0"));
        assert_eq!(manifest_v1.label, None);

        // Run 2: already saved -> not fetched again.
        pulls.lock().unwrap().clear();
        let r2 = save_apps(&server, "FAKE", dir.path(), "200").unwrap();
        assert!(r2.apps[0].saved);
        assert!(r2.apps[0].already_saved);
        assert!(pulls.lock().unwrap().is_empty());

        // Run 3: new version with failing split -> not saved, old copy untouched.
        version_two.store(true, Ordering::Release);
        fail_split.store(true, Ordering::Release);
        let r3 = save_apps(&server, "FAKE", dir.path(), "300").unwrap();
        assert!(!r3.apps[0].saved);
        assert_eq!(r3.apps[0].reason.as_deref(), Some(COPY_REFUSED_REASON));
        assert_eq!(fs::read(one_dir.join("base.apk")).unwrap(), base_v1);
        assert_eq!(fs::read(one_dir.join("split_en.apk")).unwrap(), split_v1);
        assert!(!dir.path().join("Older versions/300").exists());

        // Run 4: split succeeds -> new copy placed and old copy moved to Older versions.
        fail_split.store(false, Ordering::Release);
        let r4 = save_apps(&server, "FAKE", dir.path(), "400").unwrap();
        assert!(r4.apps[0].saved);
        assert!(!r4.apps[0].already_saved);
        assert_eq!(fs::read(one_dir.join("base.apk")).unwrap(), base_v2);
        assert_eq!(fs::read(one_dir.join("split_en.apk")).unwrap(), split_v2);
        let old_dir = dir.path().join("Older versions/400/Apps/com.example.one");
        assert_eq!(fs::read(old_dir.join("base.apk")).unwrap(), base_v1);
        assert_eq!(fs::read(old_dir.join("split_en.apk")).unwrap(), split_v1);
        let old_manifest: AppManifest =
            serde_json::from_slice(&fs::read(old_dir.join(APP_JSON)).unwrap()).unwrap();
        assert_eq!(old_manifest.version_code, Some(1));
    }

    #[test]
    fn save_apps_refuses_app_with_bad_split_or_case_collision() {
        let dir = tempfile::tempdir().unwrap();
        let (addr, _h) = start_mock_adb(Arc::new(|cmd| {
            if cmd == "pm list packages -3 --user 0" {
                return MockReply::Shell {
                    stdout: b"package:com.example.badsplit\npackage:com.example.case\n".to_vec(),
                    stderr: Vec::new(),
                    status: 0,
                    send_exit: true,
                };
            }
            if cmd == "pm path --user 0 'com.example.badsplit'" {
                return MockReply::Shell {
                    stdout: b"package:/data/app/x/base.apk\npackage:/data/app/../evil.apk\n"
                        .to_vec(),
                    stderr: Vec::new(),
                    status: 0,
                    send_exit: true,
                };
            }
            if cmd == "pm path --user 0 'com.example.case'" {
                return MockReply::Shell {
                    stdout: b"package:/data/app/x/Base.apk\npackage:/data/app/x/base.apk\n"
                        .to_vec(),
                    stderr: Vec::new(),
                    status: 0,
                    send_exit: true,
                };
            }
            panic!("unexpected command: {cmd}");
        }));

        let server = Server::new(addr).with_command_quiet_limit(Duration::from_secs(2));
        let report = save_apps(&server, "FAKE", dir.path(), "100").unwrap();
        assert_eq!(
            report.locked,
            vec!["com.example.badsplit", "com.example.case"]
        );
        assert_eq!(
            report.problems,
            vec!["1 installer path could not be read and was skipped."]
        );
        assert_eq!(
            report.apps,
            vec![
                AppResult {
                    package: "com.example.badsplit".into(),
                    saved: false,
                    already_saved: false,
                    reason: Some(BAD_PATH_REASON.into()),
                },
                AppResult {
                    package: "com.example.case".into(),
                    saved: false,
                    already_saved: false,
                    reason: Some(CASE_COLLISION_REASON.into()),
                },
            ]
        );
        assert!(!dir.path().join("Apps").exists());
    }

    #[test]
    fn save_apps_honors_stop_flag() {
        let stop = Arc::new(AtomicBool::new(true));
        let server = Server::new("127.0.0.1:1".parse().unwrap()).with_stop(stop);
        let dir = tempfile::tempdir().unwrap();
        let err = save_apps(&server, "FAKE", dir.path(), "100").unwrap_err();
        assert!(matches!(err.downcast_ref::<Error>(), Some(Error::Stopped)));
    }

    #[test]
    fn lookup_paths_treats_pm_not_found_as_refused() {
        let (addr, _h) = start_mock_adb(Arc::new(|cmd| {
            if cmd == "pm path --user 0 'com.example.one'" {
                return MockReply::Shell {
                    stdout: Vec::new(),
                    stderr: b"pm: not found\n".to_vec(),
                    status: 127,
                    send_exit: true,
                };
            }
            panic!("unexpected command: {cmd}");
        }));
        let server = Server::new(addr).with_command_quiet_limit(Duration::from_secs(2));
        let outcome = lookup_paths(&server, "FAKE", "com.example.one").unwrap();
        assert!(matches!(outcome, PathLookup::Refused(reason) if reason == PATH_REFUSED));
    }

    fn lookup_with(stdout: &'static [u8], stderr: &'static [u8], status: u8) -> PathLookup {
        let (addr, _h) = start_mock_adb(Arc::new(move |_| MockReply::Shell {
            stdout: stdout.to_vec(),
            stderr: stderr.to_vec(),
            status,
            send_exit: true,
        }));
        let server = Server::new(addr).with_command_quiet_limit(Duration::from_secs(2));
        lookup_paths(&server, "FAKE", "com.example.one").unwrap()
    }

    #[test]
    fn lookup_paths_refuses_a_list_that_came_with_an_error() {
        // The list may have ended early, so the paths in it cannot be trusted to be all of them.
        let outcome = lookup_with(
            b"package:/data/app/one/base.apk\n",
            b"java.lang.SecurityException\n",
            0,
        );
        assert!(matches!(outcome, PathLookup::Refused(reason) if reason == PATH_REFUSED));
    }

    #[test]
    fn lookup_paths_treats_an_unknown_package_as_removed() {
        let outcome = lookup_with(b"", b"Unknown package: com.example.one\n", 1);
        assert!(matches!(outcome, PathLookup::Removed));
    }

    #[test]
    fn safe_io_error_keeps_io_cause_and_drops_paths_and_package_names() {
        let secret_path = "/Users/alex/Moota/Apps/com.secret.bank/base.apk";
        let secret_pkg = "com.secret.bank";

        let raw = anyhow::Error::new(io::Error::from_raw_os_error(28))
            .context(format!("could not save {secret_path}"));
        let sanitized_raw = safe_io_error(raw, PLACE_APK_REASON);
        let found_raw = sanitized_raw
            .chain()
            .find_map(|c| c.downcast_ref::<io::Error>())
            .expect("io::Error must remain in chain");
        assert_eq!(found_raw.raw_os_error(), Some(28));
        let text_raw = format!("{sanitized_raw:#}");
        assert!(text_raw.contains(PLACE_APK_REASON));
        assert!(!text_raw.contains(secret_path));
        assert!(!text_raw.contains(secret_pkg));

        let by_kind = anyhow::Error::new(io::Error::from(io::ErrorKind::PermissionDenied))
            .context(format!("could not move {secret_path}"));
        let sanitized_kind = safe_io_error(by_kind, MOVE_OLD_REASON);
        let found_kind = sanitized_kind
            .chain()
            .find_map(|c| c.downcast_ref::<io::Error>())
            .expect("io::Error must remain in chain");
        assert_eq!(found_kind.kind(), io::ErrorKind::PermissionDenied);
        let text_kind = format!("{sanitized_kind:#}");
        assert!(text_kind.contains(MOVE_OLD_REASON));
        assert!(!text_kind.contains(secret_path));
        assert!(!text_kind.contains(secret_pkg));
    }
}
