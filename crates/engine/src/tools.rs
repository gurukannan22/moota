//! Finds Google's phone connection tool on this computer, or downloads it after the user agrees.

use crate::adb;
use anyhow::{bail, Context, Result};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use zip::ZipArchive;

const CHECK_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_DOWNLOAD_BYTES: u64 = 100 * 1024 * 1024;
const MAX_ENTRIES: usize = 2_000;
const MAX_UNPACKED_BYTES: u64 = 400 * 1024 * 1024;
const STALE_TEMP_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const DAMAGED_DOWNLOAD: &str =
    "the downloaded copy of Google's phone connection tool is damaged or incomplete. Try again";

struct Settings<'a> {
    url: &'a str,
    https_only: bool,
    connect_timeout: Duration,
    read_timeout: Duration,
    max_download_bytes: u64,
    max_entries: usize,
    max_unpacked_bytes: u64,
    check_timeout: Duration,
    stale_age: Duration,
}

impl Settings<'static> {
    fn real() -> Result<Self> {
        let url = download_url()?;
        Ok(Settings {
            url,
            https_only: true,
            connect_timeout: CONNECT_TIMEOUT,
            read_timeout: READ_TIMEOUT,
            max_download_bytes: MAX_DOWNLOAD_BYTES,
            max_entries: MAX_ENTRIES,
            max_unpacked_bytes: MAX_UNPACKED_BYTES,
            check_timeout: CHECK_TIMEOUT,
            stale_age: STALE_TEMP_AGE,
        })
    }
}

fn download_url() -> Result<&'static str> {
    #[cfg(target_os = "macos")]
    {
        Ok("https://dl.google.com/android/repository/platform-tools-latest-darwin.zip")
    }
    #[cfg(target_os = "windows")]
    {
        Ok("https://dl.google.com/android/repository/platform-tools-latest-windows.zip")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        bail!("downloading Google's phone connection tool is only supported on Mac and Windows")
    }
}

/// Finds a working copy of Google's phone connection tool, checking beside this program,
/// Android Studio's usual folders, `data_dir/platform-tools`, and absolute PATH entries.
pub fn find(data_dir: &Path) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let path_env = std::env::var_os("PATH");
    let candidates = adb::adb_candidates(
        exe.as_deref().and_then(Path::parent),
        local.as_deref(),
        home.as_deref(),
        Some(data_dir),
        path_env.as_deref(),
    );
    find_in_candidates(candidates, CHECK_TIMEOUT)
}

fn find_in_candidates(candidates: Vec<PathBuf>, timeout: Duration) -> Option<PathBuf> {
    candidates
        .into_iter()
        .find(|path| path.is_file() && check_with_timeout(path, timeout).is_ok())
}

/// Confirms that the file at `path` runs and reports itself as Google's phone connection tool.
pub fn check(adb: &Path) -> Result<()> {
    check_with_timeout(adb, CHECK_TIMEOUT)
}

fn check_with_timeout(adb: &Path, timeout: Duration) -> Result<()> {
    let output = adb::run_adb(adb, &["version"], timeout, true).map_err(|err| {
        if err.kind() == io::ErrorKind::TimedOut {
            anyhow::Error::new(err)
                .context("Google's phone connection tool took too long to answer. Try again")
        } else {
            anyhow::Error::new(err).context("could not start Google's phone connection tool")
        }
    })?;
    if output.status.code() != Some(0) {
        bail!("Google's phone connection tool did not start properly");
    }
    let text = String::from_utf8_lossy(&output.stdout);
    if !text.starts_with("Android Debug Bridge version") {
        bail!("this file is not Google's phone connection tool");
    }
    Ok(())
}

/// Downloads, checks, and unpacks Google's phone connection tool into `data_dir/platform-tools`.
/// Call this only after the person has agreed in the app.
pub fn download(
    data_dir: &Path,
    stop: &AtomicBool,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<PathBuf> {
    let settings = Settings::real()?;
    download_with(data_dir, &settings, stop, progress)
}

fn download_with(
    data_dir: &Path,
    settings: &Settings<'_>,
    stop: &AtomicBool,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<PathBuf> {
    check_stopped(stop)?;
    if settings.https_only && !settings.url.starts_with("https://") {
        bail!("refused an unsafe address while downloading Google's phone connection tool");
    }
    fs::create_dir_all(data_dir)
        .context("could not prepare a folder for Google's phone connection tool")?;
    cleanup_stale_dirs(data_dir, settings.stale_age);
    let work = WorkDir::create(data_dir)?;
    let zip_path = work.0.join("download.zip");
    let unpack_dir = work.0.join("unpacked");
    let agent = build_agent(settings);
    download_to_file(&agent, settings, &zip_path, stop, progress)?;
    unpack_zip(&zip_path, &unpack_dir, settings, stop)?;
    let staged = unpack_dir.join("platform-tools");
    let staged_adb = staged.join(adb::adb_name());
    if !staged_adb.is_file() {
        bail!("{DAMAGED_DOWNLOAD}");
    }
    check_with_timeout(&staged_adb, settings.check_timeout)?;
    check_stopped(stop)?;
    let target = data_dir.join("platform-tools");
    install_dir(&staged, &target)?;
    Ok(target.join(adb::adb_name()))
}

fn build_agent(settings: &Settings<'_>) -> ureq::Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .https_only(settings.https_only)
        .user_agent("Moota")
        .http_status_as_error(false)
        .timeout_connect(Some(settings.connect_timeout))
        .timeout_recv_response(Some(settings.read_timeout))
        .timeout_per_read(Some(settings.read_timeout))
        .tls_config(tls)
        .build()
        .into()
}

fn download_to_file(
    agent: &ureq::Agent,
    settings: &Settings<'_>,
    zip_path: &Path,
    stop: &AtomicBool,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<()> {
    check_stopped(stop)?;
    let mut response = agent.get(settings.url).call().map_err(map_download_error)?;
    check_stopped(stop)?;
    if !response.status().is_success() {
        bail!(
            "could not download Google's phone connection tool (server answered {}). \
             Try again later",
            response.status().as_u16()
        );
    }
    let announced = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());
    if announced.is_some_and(|len| len > settings.max_download_bytes) {
        bail!(
            "the download of Google's phone connection tool is larger than expected. \
             Try again later"
        );
    }
    let mut file = File::create(zip_path)
        .context("could not save Google's phone connection tool on this computer")?;
    let mut reader = response.body_mut().as_reader();
    let mut buf = [0u8; 64 * 1024];
    let mut got = 0u64;
    loop {
        check_stopped(stop)?;
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(e).context(
                    "the download of Google's phone connection tool was cut off. \
                     Check your internet connection and try again",
                );
            }
        };
        got = got.saturating_add(n as u64);
        if got > settings.max_download_bytes {
            bail!(
                "the download of Google's phone connection tool is larger than expected. \
                 Try again later"
            );
        }
        file.write_all(&buf[..n])
            .context("could not save Google's phone connection tool on this computer")?;
        progress(got, announced);
    }
    check_stopped(stop)?;
    if announced.is_some_and(|expected| got != expected) {
        bail!(
            "the download of Google's phone connection tool was incomplete or damaged. \
             Check your internet connection and try again"
        );
    }
    file.sync_all()
        .context("could not save Google's phone connection tool on this computer")?;
    Ok(())
}

fn map_download_error(err: ureq::Error) -> anyhow::Error {
    let message = match err {
        ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => {
            "could not reach Google to download the phone connection tool. \
             Check your internet connection and try again"
        }
        ureq::Error::Timeout(_) => {
            "downloading Google's phone connection tool took too long to respond. \
             Check your internet connection and try again"
        }
        ureq::Error::BadUri(_) => {
            "refused an unsafe address while downloading Google's phone connection tool"
        }
        _ => {
            "could not download Google's phone connection tool. \
             Check your internet connection and try again"
        }
    };
    anyhow::Error::new(err).context(message)
}

fn unpack_zip(
    zip_path: &Path,
    unpack_dir: &Path,
    settings: &Settings<'_>,
    stop: &AtomicBool,
) -> Result<()> {
    let file = File::open(zip_path).context(DAMAGED_DOWNLOAD)?;
    let mut archive = ZipArchive::new(file).context(DAMAGED_DOWNLOAD)?;
    if archive.len() > settings.max_entries {
        bail!("{DAMAGED_DOWNLOAD}");
    }

    // Check every entry before writing anything to disk.
    let mut seen = HashSet::new();
    let mut declared_total = 0u64;
    let mut plan = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        check_stopped(stop)?;
        let entry = archive.by_index(i).context(DAMAGED_DOWNLOAD)?;
        let is_dir = entry.is_dir();
        if entry.is_symlink() {
            bail!("{DAMAGED_DOWNLOAD}");
        }
        if let Some(mode) = entry.unix_mode() {
            let file_type = mode & 0o170000;
            let allowed = if is_dir {
                file_type == 0 || file_type == 0o040000
            } else {
                file_type == 0 || file_type == 0o100000
            };
            if !allowed {
                bail!("{DAMAGED_DOWNLOAD}");
            }
        }
        let entry_name = entry.name().context(DAMAGED_DOWNLOAD)?;
        let (rel, key) = validate_entry_name(entry.name_raw(), &entry_name, is_dir)?;
        if !seen.insert(key) {
            bail!("{DAMAGED_DOWNLOAD}");
        }
        declared_total = declared_total.saturating_add(entry.size());
        if declared_total > settings.max_unpacked_bytes {
            bail!("{DAMAGED_DOWNLOAD}");
        }
        plan.push((rel, is_dir));
    }

    fs::create_dir_all(unpack_dir)
        .context("could not prepare a folder for Google's phone connection tool")?;
    let mut real_total = 0u64;
    let mut buf = [0u8; 64 * 1024];
    for (i, (rel, is_dir)) in plan.into_iter().enumerate() {
        check_stopped(stop)?;
        let mut entry = archive.by_index(i).context(DAMAGED_DOWNLOAD)?;
        let target = unpack_dir.join(&rel);
        if is_dir {
            fs::create_dir_all(&target)
                .context("could not unpack Google's phone connection tool")?;
            // Read even directory entries to the end so their checksum is verified.
            loop {
                check_stopped(stop)?;
                let n = entry.read(&mut buf).context(DAMAGED_DOWNLOAD)?;
                if n == 0 {
                    break;
                }
                real_total = real_total.saturating_add(n as u64);
                if real_total > settings.max_unpacked_bytes {
                    bail!("{DAMAGED_DOWNLOAD}");
                }
            }
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .context("could not unpack Google's phone connection tool")?;
        }
        let mut out =
            File::create(&target).context("could not unpack Google's phone connection tool")?;
        loop {
            check_stopped(stop)?;
            let n = entry.read(&mut buf).context(DAMAGED_DOWNLOAD)?;
            if n == 0 {
                break;
            }
            real_total = real_total.saturating_add(n as u64);
            if real_total > settings.max_unpacked_bytes {
                bail!("{DAMAGED_DOWNLOAD}");
            }
            out.write_all(&buf[..n])
                .context("could not unpack Google's phone connection tool")?;
        }
        out.sync_data()
            .context("could not unpack Google's phone connection tool")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if rel == Path::new("platform-tools/adb")
                || entry.unix_mode().is_some_and(|m| m & 0o100 != 0)
            {
                0o755
            } else {
                0o644
            };
            fs::set_permissions(&target, fs::Permissions::from_mode(mode))
                .context("could not prepare Google's phone connection tool on this computer")?;
        }
    }
    Ok(())
}

fn validate_entry_name(raw: &[u8], name: &str, is_dir: bool) -> Result<(PathBuf, String)> {
    if name.is_empty()
        || raw.contains(&0)
        || name.contains('\0')
        || name.contains('\\')
        || name.contains(':')
        || name.starts_with('/')
    {
        bail!("{DAMAGED_DOWNLOAD}");
    }
    let trimmed = if is_dir {
        name.strip_suffix('/').unwrap_or(name)
    } else {
        name
    };
    let mut parts = trimmed.split('/');
    if parts.next() != Some("platform-tools") {
        bail!("{DAMAGED_DOWNLOAD}");
    }
    let mut rel = PathBuf::from("platform-tools");
    let mut depth = 0usize;
    for part in parts {
        if part.is_empty() || part == "." || part == ".." {
            bail!("{DAMAGED_DOWNLOAD}");
        }
        rel.push(part);
        depth += 1;
    }
    if !is_dir && depth == 0 {
        bail!("{DAMAGED_DOWNLOAD}");
    }
    Ok((rel, trimmed.to_lowercase()))
}

fn install_dir(staged: &Path, target: &Path) -> Result<()> {
    let parent = target
        .parent()
        .context("could not find the folder for Google's phone connection tool")?;
    let aside = if fs::symlink_metadata(target).is_ok() {
        let path = unique_aside_path(parent)?;
        fs::rename(target, &path)
            .context("could not replace the previous copy of Google's phone connection tool")?;
        Some(path)
    } else {
        None
    };
    if let Err(err) = fs::rename(staged, target) {
        let message: String = match aside {
            Some(old) if fs::symlink_metadata(target).is_err() => match fs::rename(&old, target) {
                Ok(()) => {
                    "could not move Google's phone connection tool into place. Try again".into()
                }
                Err(restore_err) => format!(
                    "could not replace Google's phone connection tool, and could not put the \
                     previous copy back ({restore_err}). Download the tool again"
                ),
            },
            Some(_) => "could not replace Google's phone connection tool, and the previous copy \
                 could not be put back. Download the tool again"
                .into(),
            None => "could not move Google's phone connection tool into place. Try again".into(),
        };
        return Err(err).context(message);
    }
    if let Some(old) = aside {
        let _ = fs::remove_dir_all(old);
    }
    Ok(())
}

fn unique_aside_path(parent: &Path) -> Result<PathBuf> {
    let pid = std::process::id();
    let mut n = 0u64;
    loop {
        let candidate = parent.join(format!(".platform-tools-old-{pid}-{n}"));
        n += 1;
        match fs::symlink_metadata(&candidate) {
            Ok(_) => continue,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(candidate),
            Err(e) => {
                return Err(e).context(
                    "could not replace the previous copy of Google's phone connection tool",
                );
            }
        }
    }
}

fn check_stopped(stop: &AtomicBool) -> Result<()> {
    if stop.load(Ordering::Acquire) {
        Err(adb::Error::Stopped.into())
    } else {
        Ok(())
    }
}

fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_stale_temp_name(name: &std::ffi::OsStr) -> bool {
    let Some(text) = name.to_str() else {
        return false;
    };
    let Some(rest) = text
        .strip_prefix(".platform-tools-old-")
        .or_else(|| text.strip_prefix(".platform-tools-"))
    else {
        return false;
    };
    let Some((pid, n)) = rest.split_once('-') else {
        return false;
    };
    is_ascii_digits(pid) && is_ascii_digits(n)
}

fn cleanup_stale_dirs(data_dir: &Path, max_age: Duration) {
    let Ok(entries) = fs::read_dir(data_dir) else {
        return;
    };
    for entry in entries.flatten() {
        if !is_stale_temp_name(&entry.file_name()) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let stale = meta
            .modified()
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age >= max_age);
        if stale {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

struct WorkDir(PathBuf);

impl WorkDir {
    fn create(data_dir: &Path) -> Result<Self> {
        let pid = std::process::id();
        let mut n = 0u64;
        loop {
            let candidate = data_dir.join(format!(".platform-tools-{pid}-{n}"));
            n += 1;
            match fs::create_dir(&candidate) {
                Ok(()) => return Ok(WorkDir(candidate)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(e)
                        .context("could not prepare a folder for Google's phone connection tool");
                }
            }
        }
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::net::TcpListener;
    use std::thread;
    #[cfg(unix)]
    use std::time::Instant;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    #[cfg(unix)]
    const GOOD_SCRIPT: &[u8] = b"#!/bin/sh\necho 'Android Debug Bridge version 1.0.41'\n";
    #[cfg(unix)]
    const BAD_SCRIPT: &[u8] = b"#!/bin/sh\necho 'not adb'\n";
    #[cfg(unix)]
    const ADB_BYTES: &[u8] = GOOD_SCRIPT;
    #[cfg(not(unix))]
    const ADB_BYTES: &[u8] = b"not run before refusal";

    #[derive(Clone)]
    enum Reply {
        Bytes(Vec<u8>),
        Status(u16, &'static str, Vec<u8>),
        CutHalf(Vec<u8>),
        WrongLength(Vec<u8>, usize),
        Chunked(Vec<u8>),
        Slow(Vec<u8>, usize),
    }

    fn serve_once(reply: Reply) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}/platform-tools.zip");
        let handle = thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut req = [0u8; 4096];
            let _ = stream.read(&mut req);
            match reply {
                Reply::Bytes(body) => {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                }
                Reply::Status(code, text, body) => {
                    let head = format!(
                        "HTTP/1.1 {code} {text}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                }
                Reply::CutHalf(body) => {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body[..body.len() / 2]);
                }
                Reply::WrongLength(body, announced) => {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {announced}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                }
                Reply::Chunked(body) => {
                    let head =
                        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(head.as_bytes());
                    let size = format!("{:x}\r\n", body.len());
                    let _ = stream.write_all(size.as_bytes());
                    let _ = stream.write_all(&body);
                    let _ = stream.write_all(b"\r\n0\r\n\r\n");
                }
                Reply::Slow(body, chunk) => {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.flush();
                    for part in body.chunks(chunk.max(1)) {
                        if stream.write_all(part).is_err() || stream.flush().is_err() {
                            break;
                        }
                        thread::sleep(Duration::from_millis(25));
                    }
                }
            }
            let _ = stream.flush();
        });
        (url, handle)
    }

    fn test_settings(url: &str) -> Settings<'_> {
        Settings {
            url,
            https_only: false,
            connect_timeout: Duration::from_secs(5),
            read_timeout: Duration::from_secs(5),
            max_download_bytes: 100 * 1024 * 1024,
            max_entries: 2_000,
            max_unpacked_bytes: 400 * 1024 * 1024,
            check_timeout: Duration::from_secs(5),
            stale_age: STALE_TEMP_AGE,
        }
    }

    fn build_zip(entries: &[(&str, &[u8], CompressionMethod, Option<u32>)]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut writer = ZipWriter::new(Cursor::new(&mut buf));
            for &(name, data, method, mode) in entries {
                let mut opts = SimpleFileOptions::default().compression_method(method);
                if let Some(m) = mode {
                    opts = opts.unix_permissions(m & 0o777);
                }
                if name.ends_with('/') {
                    writer.add_directory(name, opts).unwrap();
                } else {
                    writer.start_file(name, opts).unwrap();
                    writer.write_all(data).unwrap();
                }
            }
            writer.finish().unwrap();
        }
        for &(name, _, _, mode) in entries {
            if let Some(m) = mode.filter(|&m| m > 0o777) {
                patch_unix_mode(&mut buf, name, m);
            }
        }
        buf
    }

    fn patch_unix_mode(zip: &mut [u8], target_name: &str, mode: u32) {
        let mut patched = false;
        let mut i = 0;
        while i + 46 <= zip.len() {
            if &zip[i..i + 4] == b"PK\x01\x02" {
                let name_len = u16::from_le_bytes([zip[i + 28], zip[i + 29]]) as usize;
                let extra_len = u16::from_le_bytes([zip[i + 30], zip[i + 31]]) as usize;
                let comment_len = u16::from_le_bytes([zip[i + 32], zip[i + 33]]) as usize;
                let name_start = i + 46;
                let name_end = name_start + name_len;
                if name_end <= zip.len() && &zip[name_start..name_end] == target_name.as_bytes() {
                    // Byte 5 is "made by" OS; 3 means Unix so zip reads the upper 16 bits as mode.
                    zip[i + 5] = 3;
                    zip[i + 38..i + 42].copy_from_slice(&(mode << 16).to_le_bytes());
                    patched = true;
                }
                i = name_end + extra_len + comment_len;
            } else {
                i += 1;
            }
        }
        assert!(patched, "entry {target_name:?} not found in zip");
    }

    fn read_unix_mode(zip: &[u8], target_name: &str) -> Option<u32> {
        let mut i = 0;
        while i + 46 <= zip.len() {
            if &zip[i..i + 4] == b"PK\x01\x02" {
                let name_len = u16::from_le_bytes([zip[i + 28], zip[i + 29]]) as usize;
                let extra_len = u16::from_le_bytes([zip[i + 30], zip[i + 31]]) as usize;
                let comment_len = u16::from_le_bytes([zip[i + 32], zip[i + 33]]) as usize;
                let name_start = i + 46;
                let name_end = name_start + name_len;
                if name_end <= zip.len() && &zip[name_start..name_end] == target_name.as_bytes() {
                    let ext =
                        u32::from_le_bytes([zip[i + 38], zip[i + 39], zip[i + 40], zip[i + 41]]);
                    return Some(ext >> 16);
                }
                i = name_end + extra_len + comment_len;
            } else {
                i += 1;
            }
        }
        None
    }

    fn snapshot_dir(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut items = Vec::new();
        walk(dir, dir, &mut items);
        items.sort_by(|a, b| a.0.cmp(&b.0));
        items
    }

    fn walk(base: &Path, dir: &Path, items: &mut Vec<(String, Vec<u8>)>) {
        if !dir.exists() {
            return;
        }
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if path.is_dir() {
                items.push((format!("{rel}/"), Vec::new()));
                walk(base, &path, items);
            } else {
                items.push((rel, fs::read(&path).unwrap()));
            }
        }
    }

    #[cfg(unix)]
    fn write_script(path: &Path, body: &[u8]) {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn good_entries<'a>() -> Vec<(&'a str, &'a [u8], CompressionMethod, Option<u32>)> {
        let adb_entry = if cfg!(windows) {
            "platform-tools/adb.exe"
        } else {
            "platform-tools/adb"
        };
        vec![
            (
                "platform-tools/",
                b"",
                CompressionMethod::Stored,
                Some(0o040755),
            ),
            (
                adb_entry,
                ADB_BYTES,
                CompressionMethod::Deflated,
                Some(0o100755),
            ),
        ]
    }

    fn build_zip_with_extra<'a>(
        extra: &[(&'a str, &'a [u8], CompressionMethod, Option<u32>)],
    ) -> Vec<u8> {
        let mut entries = good_entries();
        entries.extend_from_slice(extra);
        build_zip(&entries)
    }

    fn patch_uncompressed_size_for(zip: &mut [u8], target_name: &str, new_size: u32) {
        let le = new_size.to_le_bytes();
        let mut local_patched = false;
        let mut central_patched = false;
        let mut i = 0;
        while i + 30 <= zip.len() {
            if &zip[i..i + 4] == b"PK\x03\x04" {
                let name_len = u16::from_le_bytes([zip[i + 26], zip[i + 27]]) as usize;
                let extra_len = u16::from_le_bytes([zip[i + 28], zip[i + 29]]) as usize;
                let name_start = i + 30;
                let name_end = name_start + name_len;
                if name_end <= zip.len() && &zip[name_start..name_end] == target_name.as_bytes() {
                    zip[i + 22..i + 26].copy_from_slice(&le);
                    local_patched = true;
                }
                i = name_end + extra_len;
            } else if i + 46 <= zip.len() && &zip[i..i + 4] == b"PK\x01\x02" {
                let name_len = u16::from_le_bytes([zip[i + 28], zip[i + 29]]) as usize;
                let extra_len = u16::from_le_bytes([zip[i + 30], zip[i + 31]]) as usize;
                let comment_len = u16::from_le_bytes([zip[i + 32], zip[i + 33]]) as usize;
                let name_start = i + 46;
                let name_end = name_start + name_len;
                if name_end <= zip.len() && &zip[name_start..name_end] == target_name.as_bytes() {
                    zip[i + 24..i + 28].copy_from_slice(&le);
                    central_patched = true;
                }
                i = name_end + extra_len + comment_len;
            } else {
                i += 1;
            }
        }
        assert!(
            local_patched && central_patched,
            "entry {target_name:?} headers not found in zip"
        );
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn real_settings_enforce_https_google_url_and_limits() {
        let settings = Settings::real().unwrap();
        assert!(settings.https_only);
        assert!(settings.url.starts_with("https://dl.google.com/"));
        assert!(!settings.connect_timeout.is_zero());
        assert!(!settings.read_timeout.is_zero());
        assert!(settings.max_download_bytes > 0);
        assert!(settings.max_entries > 0);
        assert!(settings.max_unpacked_bytes > 0);
        assert!(!settings.check_timeout.is_zero());
        assert!(!settings.stale_age.is_zero());
    }

    #[test]
    fn real_settings_refuse_plain_http() {
        let (url, handle) = serve_once(Reply::Status(200, "OK", Vec::new()));
        let settings = Settings {
            url: &url,
            https_only: true,
            ..test_settings(&url)
        };
        let dir = tempfile::tempdir().unwrap();
        let stop = AtomicBool::new(false);
        let err = download_with(dir.path(), &settings, &stop, &mut |_, _| {}).unwrap_err();
        assert!(format!("{err:#}").contains("unsafe address"));
        assert!(snapshot_dir(dir.path()).is_empty());
        drop(handle);
    }

    #[cfg(unix)]
    #[test]
    fn find_checks_order_skips_broken_and_ignores_relative_path() {
        use std::ffi::OsString;
        let root = tempfile::tempdir().unwrap();
        let exe_dir = root.path().join("exe");
        let data_dir = root.path().join("data");
        let path_dir = root.path().join("pathdir");

        write_script(&exe_dir.join("adb"), BAD_SCRIPT);
        let good = path_dir.join("adb");
        write_script(&good, GOOD_SCRIPT);

        let relative = OsString::from("relative/bin::");
        let mut combined = OsString::from(&relative);
        combined.push(&path_dir);

        let candidates =
            adb::adb_candidates(Some(&exe_dir), None, None, Some(&data_dir), Some(&combined));
        assert!(!candidates
            .iter()
            .any(|p| p.starts_with("relative/bin") || p == Path::new("adb")));
        assert_eq!(
            find_in_candidates(candidates, Duration::from_secs(5)),
            Some(good)
        );

        // data_dir/platform-tools beats PATH.
        let data_adb = data_dir.join("platform-tools/adb");
        write_script(&data_adb, GOOD_SCRIPT);
        let candidates2 = adb::adb_candidates(
            Some(&exe_dir),
            None,
            None,
            Some(&data_dir),
            Some(path_dir.as_os_str()),
        );
        assert_eq!(
            find_in_candidates(candidates2, Duration::from_secs(5)),
            Some(data_adb)
        );
    }

    #[cfg(unix)]
    #[test]
    fn check_ends_hanging_program_in_time() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("adb");
        write_script(&script, b"#!/bin/sh\nsleep 30\n");
        let started = Instant::now();
        let err = check_with_timeout(&script, Duration::from_millis(250)).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(format!("{err:#}").contains("too long"));
    }

    // Needs a shell script to run the version command.
    #[cfg(unix)]
    #[test]
    fn check_refuses_right_version_text_with_nonzero_exit() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("adb");
        write_script(
            &script,
            b"#!/bin/sh\necho 'Android Debug Bridge version 1.0.41'\nexit 1\n",
        );
        let err = check_with_timeout(&script, Duration::from_secs(5)).unwrap_err();
        assert_eq!(
            format!("{err:#}"),
            "Google's phone connection tool did not start properly"
        );
    }

    #[cfg(unix)]
    #[test]
    fn download_succeeds_sets_exec_strips_special_bits_and_replaces_old() {
        use std::os::unix::fs::PermissionsExt;
        let zip = build_zip(&[
            (
                "platform-tools/",
                b"",
                CompressionMethod::Stored,
                Some(0o040755),
            ),
            (
                "platform-tools/adb",
                GOOD_SCRIPT,
                CompressionMethod::Deflated,
                Some(0o104755),
            ),
            (
                "platform-tools/notice.txt",
                b"ok",
                CompressionMethod::Stored,
                Some(0o100666),
            ),
        ]);
        // Confirm the raw central directory header holds the setuid bit (zip's reader strips it).
        assert_eq!(read_unix_mode(&zip, "platform-tools/adb"), Some(0o104755));
        let (url, handle) = serve_once(Reply::Bytes(zip.clone()));
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("platform-tools")).unwrap();
        fs::write(dir.path().join("platform-tools/old.txt"), b"old").unwrap();

        let stop = AtomicBool::new(false);
        let mut last = (0u64, None);
        let installed = download_with(dir.path(), &test_settings(&url), &stop, &mut |got, tot| {
            last = (got, tot);
        })
        .unwrap();
        handle.join().unwrap();

        assert_eq!(installed, dir.path().join("platform-tools/adb"));
        assert_eq!(last, (zip.len() as u64, Some(zip.len() as u64)));
        assert!(!dir.path().join("platform-tools/old.txt").exists());
        let mode = fs::metadata(&installed).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o755);
        let notice_mode = fs::metadata(dir.path().join("platform-tools/notice.txt"))
            .unwrap()
            .permissions()
            .mode()
            & 0o7777;
        assert_eq!(notice_mode, 0o644);
        let entries: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["platform-tools"]);
    }

    #[test]
    fn download_rejects_cut_wrong_length_and_404() {
        let zip = build_zip(&good_entries());

        // Cut halfway and wrong announced length: ureq may report an early-EOF I/O error
        // before the post-read Content-Length comparison runs, so accept either message.
        for (label, reply) in [
            ("cut half", Reply::CutHalf(zip.clone())),
            (
                "wrong length",
                Reply::WrongLength(zip.clone(), zip.len() + 25),
            ),
        ] {
            let (url, handle) = serve_once(reply);
            let dir = tempfile::tempdir().unwrap();
            let stop = AtomicBool::new(false);
            let err =
                download_with(dir.path(), &test_settings(&url), &stop, &mut |_, _| {}).unwrap_err();
            handle.join().unwrap();
            let msg = format!("{err:#}");
            assert!(
                msg.contains("was incomplete or damaged") || msg.contains("was cut off"),
                "{label}: unexpected error: {msg}"
            );
            assert!(snapshot_dir(dir.path()).is_empty(), "{label}: left files");
        }

        for (code, reason) in [(404, "Not Found"), (500, "Internal Server Error")] {
            let (url, handle) = serve_once(Reply::Status(code, reason, zip.clone()));
            let dir = tempfile::tempdir().unwrap();
            let stop = AtomicBool::new(false);
            let err =
                download_with(dir.path(), &test_settings(&url), &stop, &mut |_, _| {}).unwrap_err();
            handle.join().unwrap();
            assert_eq!(
                format!("{err:#}"),
                format!(
                    "could not download Google's phone connection tool \
                     (server answered {code}). Try again later"
                )
            );
            assert!(
                snapshot_dir(dir.path()).is_empty(),
                "status {code}: left files"
            );
        }
    }

    #[test]
    fn download_rejects_non_zip_truncated_zip_and_one_changed_byte() {
        let zip = build_zip_with_extra(&[(
            "platform-tools/data.txt",
            b"checksum-payload",
            CompressionMethod::Stored,
            None,
        )]);
        let truncated = zip[..zip.len() - 10].to_vec();
        let mut flipped = zip.clone();
        let pos = flipped
            .windows(16)
            .position(|w| w == b"checksum-payload")
            .expect("payload in stored zip");
        flipped[pos] ^= 1;

        for (label, body) in [
            ("not a zip", b"not a zip file".to_vec()),
            ("truncated", truncated),
            ("one changed byte", flipped),
        ] {
            let (url, handle) = serve_once(Reply::Bytes(body));
            let dir = tempfile::tempdir().unwrap();
            let stop = AtomicBool::new(false);
            let err =
                download_with(dir.path(), &test_settings(&url), &stop, &mut |_, _| {}).unwrap_err();
            handle.join().unwrap();
            let msg = format!("{err:#}");
            assert!(
                msg.contains(DAMAGED_DOWNLOAD),
                "{label}: unexpected error: {msg}"
            );
            assert!(snapshot_dir(dir.path()).is_empty(), "{label}: left files");
        }
    }

    #[test]
    fn download_refuses_every_unsafe_entry_and_leaves_data_dir_unchanged() {
        let bad_names = [
            "../escape",
            "platform-tools/../../escape",
            "/etc/passwd",
            "platform-tools/C:/bad",
            "platform-tools\\adb",
            "platform-tools/a\\b",
            "platform-tools/..\\..\\escape",
            "other/file",
            "platform-tools-fake/adb",
            "platform-tools/a\0b",
            "platform-tools/./x",
            "platform-tools//x",
        ];
        for bad in bad_names {
            let zip = build_zip_with_extra(&[(bad, b"x", CompressionMethod::Stored, None)]);
            let (url, handle) = serve_once(Reply::Bytes(zip));
            let outer = tempfile::tempdir().unwrap();
            let dir = outer.path().join("data");
            fs::create_dir_all(&dir).unwrap();
            let stop = AtomicBool::new(false);
            let err = download_with(&dir, &test_settings(&url), &stop, &mut |_, _| {}).unwrap_err();
            handle.join().unwrap();
            let msg = format!("{err:#}");
            assert!(
                msg.contains(DAMAGED_DOWNLOAD),
                "case {bad:?}: unexpected error: {msg}"
            );
            assert!(snapshot_dir(&dir).is_empty(), "case {bad:?}: left files");
            assert!(!outer.path().join("escape").exists());
        }

        let symlink_zip = build_zip_with_extra(&[(
            "platform-tools/link",
            b"/etc/passwd",
            CompressionMethod::Stored,
            Some(0o120777),
        )]);
        {
            let mut archive = ZipArchive::new(Cursor::new(&symlink_zip)).unwrap();
            let entry = archive.by_name("platform-tools/link").unwrap();
            assert!(entry.is_symlink());
        }
        let fifo_zip = build_zip_with_extra(&[(
            "platform-tools/pipe",
            b"",
            CompressionMethod::Stored,
            Some(0o010644),
        )]);
        assert_eq!(
            read_unix_mode(&fifo_zip, "platform-tools/pipe"),
            Some(0o010644)
        );
        let dup_zip = build_zip_with_extra(&[
            (
                "platform-tools/extra",
                b"one",
                CompressionMethod::Stored,
                None,
            ),
            (
                "platform-tools/EXTRA",
                b"two",
                CompressionMethod::Stored,
                None,
            ),
        ]);
        let too_many_zip = build_zip_with_extra(&[
            ("platform-tools/1", b"a", CompressionMethod::Stored, None),
            ("platform-tools/2", b"a", CompressionMethod::Stored, None),
            ("platform-tools/3", b"a", CompressionMethod::Stored, None),
        ]);

        for (label, zip, max_entries) in [
            ("symlink", symlink_zip, 10),
            ("fifo", fifo_zip, 10),
            ("case-insensitive duplicate", dup_zip, 10),
            ("too many entries", too_many_zip, 4),
        ] {
            let (url, handle) = serve_once(Reply::Bytes(zip));
            let dir = tempfile::tempdir().unwrap();
            let settings = Settings {
                max_entries,
                ..test_settings(&url)
            };
            let stop = AtomicBool::new(false);
            let err = download_with(dir.path(), &settings, &stop, &mut |_, _| {}).unwrap_err();
            handle.join().unwrap();
            let msg = format!("{err:#}");
            assert!(
                msg.contains(DAMAGED_DOWNLOAD),
                "case {label}: unexpected error: {msg}"
            );
            assert!(
                snapshot_dir(dir.path()).is_empty(),
                "case {label}: left files"
            );
        }
    }

    #[test]
    fn download_refuses_too_large_declared_and_real() {
        let too_large = "the download of Google's phone connection tool is larger than expected. \
             Try again later";
        let pad = vec![b'p'; 2_000];
        let large_zip = build_zip_with_extra(&[(
            "platform-tools/pad.bin",
            &pad,
            CompressionMethod::Stored,
            None,
        )]);
        let max_download_bytes = large_zip.len() as u64 - 1;

        // Announced Content-Length over the limit must fail before calling progress.
        let (url, handle) = serve_once(Reply::Bytes(large_zip.clone()));
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings {
            max_download_bytes,
            ..test_settings(&url)
        };
        let mut called = false;
        let err = download_with(
            dir.path(),
            &settings,
            &AtomicBool::new(false),
            &mut |_, _| called = true,
        )
        .unwrap_err();
        handle.join().unwrap();
        assert_eq!(format!("{err:#}"), too_large);
        assert!(
            !called,
            "progress must not be called when announced size exceeds limit"
        );
        assert!(snapshot_dir(dir.path()).is_empty());

        // Chunked body (no Content-Length) over the limit must fail while streaming.
        let (url, handle) = serve_once(Reply::Chunked(large_zip));
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings {
            max_download_bytes,
            ..test_settings(&url)
        };
        let err = download_with(
            dir.path(),
            &settings,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap_err();
        handle.join().unwrap();
        assert_eq!(format!("{err:#}"), too_large);
        assert!(snapshot_dir(dir.path()).is_empty());

        // Declared unpacked size over the limit.
        let big = vec![b'a'; 2_000];
        let zip = build_zip_with_extra(&[(
            "platform-tools/big.bin",
            &big,
            CompressionMethod::Deflated,
            None,
        )]);
        let (url, handle) = serve_once(Reply::Bytes(zip.clone()));
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings {
            max_unpacked_bytes: 500,
            ..test_settings(&url)
        };
        let err = download_with(
            dir.path(),
            &settings,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap_err();
        handle.join().unwrap();
        assert!(format!("{err:#}").contains(DAMAGED_DOWNLOAD));
        assert!(snapshot_dir(dir.path()).is_empty());

        // Lie about big.bin's uncompressed size so only the real byte count catches it.
        let mut lied = zip;
        patch_uncompressed_size_for(&mut lied, "platform-tools/big.bin", 10);
        let (url, handle) = serve_once(Reply::Bytes(lied));
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings {
            max_unpacked_bytes: 500,
            ..test_settings(&url)
        };
        let err = download_with(
            dir.path(),
            &settings,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap_err();
        handle.join().unwrap();
        assert!(format!("{err:#}").contains(DAMAGED_DOWNLOAD));
        assert!(snapshot_dir(dir.path()).is_empty());
    }

    #[test]
    fn download_stops_midway_and_cleans_up() {
        let body = vec![b'z'; 200_000];
        let body_len = body.len() as u64;
        let (url, handle) = serve_once(Reply::Slow(body, 16_384));
        let dir = tempfile::tempdir().unwrap();
        let stop = AtomicBool::new(false);
        let mut last_got = 0u64;
        let err = download_with(dir.path(), &test_settings(&url), &stop, &mut |got, _| {
            last_got = got;
            if got > 0 {
                stop.store(true, Ordering::SeqCst);
            }
        })
        .unwrap_err();
        let _ = handle.join();
        assert!(matches!(
            err.downcast_ref::<adb::Error>(),
            Some(adb::Error::Stopped)
        ));
        assert!(
            last_got > 0 && last_got < body_len / 2,
            "stopped at {last_got} of {body_len}"
        );
        assert!(snapshot_dir(dir.path()).is_empty());
    }

    #[test]
    fn install_dir_restores_old_copy_when_staged_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let staged = dir.path().join("missing-staged");
        let target = dir.path().join("platform-tools");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("keep.txt"), b"original").unwrap();
        let before = snapshot_dir(dir.path());

        let err = install_dir(&staged, &target).unwrap_err();
        assert!(format!("{err:#}")
            .contains("could not move Google's phone connection tool into place. Try again"));
        assert_eq!(snapshot_dir(dir.path()), before);

        let empty_dir = tempfile::tempdir().unwrap();
        let err2 = install_dir(
            &empty_dir.path().join("missing-staged"),
            &empty_dir.path().join("platform-tools"),
        )
        .unwrap_err();
        assert!(format!("{err2:#}")
            .contains("could not move Google's phone connection tool into place. Try again"));
        assert!(snapshot_dir(empty_dir.path()).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn download_keeps_earlier_folder_when_new_adb_fails_check() {
        let zip = build_zip(&[(
            "platform-tools/adb",
            BAD_SCRIPT,
            CompressionMethod::Stored,
            Some(0o100755),
        )]);
        let (url, handle) = serve_once(Reply::Bytes(zip));
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("platform-tools")).unwrap();
        fs::write(dir.path().join("platform-tools/keep.txt"), b"original").unwrap();
        let before = snapshot_dir(dir.path());

        let stop = AtomicBool::new(false);
        let err =
            download_with(dir.path(), &test_settings(&url), &stop, &mut |_, _| {}).unwrap_err();
        handle.join().unwrap();
        assert_eq!(
            format!("{err:#}"),
            "this file is not Google's phone connection tool"
        );
        assert_eq!(snapshot_dir(dir.path()), before);
    }

    #[test]
    fn download_cleans_only_old_exact_temp_folders() {
        let dir = tempfile::tempdir().unwrap();
        let stale_work = dir.path().join(".platform-tools-123-0");
        let stale_old = dir.path().join(".platform-tools-old-456-7");
        fs::create_dir_all(&stale_work).unwrap();
        fs::write(stale_work.join("part"), b"stale").unwrap();
        fs::create_dir_all(&stale_old).unwrap();
        fs::write(stale_old.join("part"), b"stale").unwrap();

        let lookalikes = [
            ".platform-tools-123-0.bak",
            ".platform-tools-123-0-1",
            ".platform-tools-abc-0",
            ".platform-tools-123",
            ".platform-tools-123-",
            ".platform-tools--0",
            ".platform-tools-old-123",
            ".platform-tools-old--0",
            "platform-tools-123-0",
        ];
        for name in lookalikes {
            fs::create_dir_all(dir.path().join(name)).unwrap();
        }
        let regular_file = dir.path().join(".platform-tools-999-0");
        fs::write(&regular_file, b"keep file").unwrap();

        // Fresh folders stay when the age limit has not passed.
        let (url, handle) = serve_once(Reply::Status(404, "Not Found", Vec::new()));
        let fresh_settings = Settings {
            stale_age: Duration::from_secs(3600),
            ..test_settings(&url)
        };
        let _ = download_with(
            dir.path(),
            &fresh_settings,
            &AtomicBool::new(false),
            &mut |_, _| {},
        );
        handle.join().unwrap();
        assert!(stale_work.exists());
        assert!(stale_old.exists());

        // With a zero age limit, exact stale folders are removed while look-alikes stay.
        let (url, handle) = serve_once(Reply::Status(404, "Not Found", Vec::new()));
        let stale_settings = Settings {
            stale_age: Duration::ZERO,
            ..test_settings(&url)
        };
        let _ = download_with(
            dir.path(),
            &stale_settings,
            &AtomicBool::new(false),
            &mut |_, _| {},
        );
        handle.join().unwrap();
        assert!(!stale_work.exists());
        assert!(!stale_old.exists());
        assert!(regular_file.exists());
        for name in lookalikes {
            assert!(
                dir.path().join(name).exists(),
                "look-alike {name} should stay"
            );
        }
    }
}
