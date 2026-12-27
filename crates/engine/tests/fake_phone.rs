#![cfg(unix)]

use moota_engine::adb;
use moota_engine::backup;
use moota_engine::kinds::{self, Kind};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, UNIX_EPOCH};
use tempfile::TempDir;

const SERIAL: &str = "FAKE1234";
const PHONE_STORAGE: &[u8] = b"/storage";
const INTERNAL_ROOT: &[u8] = b"/storage/emulated/0";
const MAX_CHUNK: usize = 64 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const RECONNECT: &str = "Reconnect the phone and run the same command to continue";

fn test_phone() -> backup::Phone {
    backup::Phone {
        serial: SERIAL.to_string(),
        model: Some("Test Phone".to_string()),
    }
}

#[derive(Clone)]
struct FindOverride {
    status: u8,
    stderr: Vec<u8>,
    truncate_stdout: bool,
}

#[derive(Default)]
struct Faults {
    /// Pairs of (phone_path, disk_alias_path), both starting with "/storage/".
    aliases: Vec<(Vec<u8>, Vec<u8>)>,
    recv_log: Vec<Vec<u8>>,
    drop_halfway: Option<Vec<u8>>,
    stall_halfway: Option<Vec<u8>>,
    corrupt_once: HashSet<Vec<u8>>,
    corrupt_always: HashSet<Vec<u8>>,
    refuse_recv: HashMap<Vec<u8>, String>,
    cut_find_root: HashSet<Vec<u8>>,
    silent_find_root: HashSet<Vec<u8>>,
    checksum_delay: Option<Duration>,
    stop_after_checksum: Option<Arc<AtomicBool>>,
    find_status: HashMap<Vec<u8>, FindOverride>,
    transport_fail_after: Option<usize>,
}

struct Shared {
    disk_storage: Vec<u8>,
    shim_path: OsString,
    stop: AtomicBool,
    stall_release: AtomicBool,
    silent_find_release: AtomicBool,
    checksum_delay_release: AtomicBool,
    faults: Mutex<Faults>,
}

struct FakePhone {
    _storage_dir: TempDir,
    _shim_dir: TempDir,
    addr: SocketAddr,
    shared: Arc<Shared>,
    accept_thread: Option<JoinHandle<()>>,
}

impl FakePhone {
    fn start() -> Self {
        let storage_dir = TempDir::new().expect("storage tempdir");
        let canonical = fs::canonicalize(storage_dir.path()).expect("canonical storage");
        let disk_storage_path = canonical.join("storage");
        let internal_disk = disk_storage_path.join("emulated/0");
        fs::create_dir_all(&internal_disk).expect("create internal storage");

        let shim_dir = TempDir::new().expect("shim tempdir");
        let shim_path = create_shims(shim_dir.path(), &internal_disk);

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake adb");
        let addr = listener.local_addr().expect("local addr");
        let shared = Arc::new(Shared {
            disk_storage: disk_storage_path.into_os_string().into_vec(),
            shim_path,
            stop: AtomicBool::new(false),
            stall_release: AtomicBool::new(true),
            silent_find_release: AtomicBool::new(true),
            checksum_delay_release: AtomicBool::new(true),
            faults: Mutex::new(Faults::default()),
        });

        let shared_bg = Arc::clone(&shared);
        let accept_thread = thread::spawn(move || {
            for incoming in listener.incoming() {
                if shared_bg.stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = incoming else { continue };
                let shared_conn = Arc::clone(&shared_bg);
                thread::spawn(move || {
                    let _ = handle_connection(stream, &shared_conn);
                });
            }
        });

        FakePhone {
            _storage_dir: storage_dir,
            _shim_dir: shim_dir,
            addr,
            shared,
            accept_thread: Some(accept_thread),
        }
    }

    fn server(&self) -> adb::Server {
        adb::Server::new(self.addr)
    }

    fn addr(&self) -> SocketAddr {
        self.addr
    }

    fn serial(&self) -> &str {
        SERIAL
    }

    fn add_sd_card(&self, name: &str) {
        let path = PathBuf::from(OsString::from_vec(self.shared.disk_storage.clone())).join(name);
        fs::create_dir_all(path).expect("create sd card");
    }

    fn put(&self, phone_path: &[u8], data: &[u8], modified: u64) {
        let disk = self.map_to_disk(phone_path);
        write_disk_file(&disk, data, modified);
    }

    fn put_aliased(&self, phone_path: &[u8], disk_rel: &str, data: &[u8], modified: u64) {
        let alias_phone = format!("/storage/{disk_rel}").into_bytes();
        self.shared
            .faults
            .lock()
            .expect("lock")
            .aliases
            .push((phone_path.to_vec(), alias_phone.clone()));
        let disk = self.map_to_disk(&alias_phone);
        write_disk_file(&disk, data, modified);
    }

    fn recv_log(&self) -> Vec<Vec<u8>> {
        self.shared.faults.lock().expect("lock").recv_log.clone()
    }

    fn clear_recv_log(&self) {
        self.shared.faults.lock().expect("lock").recv_log.clear();
    }

    fn set_drop_halfway(&self, phone_path: Option<&[u8]>) {
        self.shared.faults.lock().expect("lock").drop_halfway = phone_path.map(|p| p.to_vec());
    }

    fn set_stall_halfway(&self, phone_path: Option<&[u8]>) {
        self.shared
            .stall_release
            .store(phone_path.is_none(), Ordering::SeqCst);
        self.shared.faults.lock().expect("lock").stall_halfway = phone_path.map(|p| p.to_vec());
    }

    fn set_corrupt_once(&self, phone_path: &[u8]) {
        self.shared
            .faults
            .lock()
            .expect("lock")
            .corrupt_once
            .insert(phone_path.to_vec());
    }

    fn set_corrupt_always(&self, phone_path: &[u8]) {
        self.shared
            .faults
            .lock()
            .expect("lock")
            .corrupt_always
            .insert(phone_path.to_vec());
    }

    fn refuse_recv(&self, phone_path: &[u8], reason: &str) {
        self.shared
            .faults
            .lock()
            .expect("lock")
            .refuse_recv
            .insert(phone_path.to_vec(), reason.to_string());
    }

    fn set_cut_find(&self, root: &[u8], cut: bool) {
        let mut faults = self.shared.faults.lock().expect("lock");
        if cut {
            faults.cut_find_root.insert(root.to_vec());
        } else {
            faults.cut_find_root.remove(root);
        }
    }

    fn set_silent_find(&self, root: &[u8], silent: bool) {
        let mut faults = self.shared.faults.lock().expect("lock");
        if silent {
            faults.silent_find_root.insert(root.to_vec());
        } else {
            faults.silent_find_root.remove(root);
        }
        self.shared
            .silent_find_release
            .store(faults.silent_find_root.is_empty(), Ordering::SeqCst);
    }

    fn set_checksum_delay(&self, delay: Option<Duration>) {
        let mut faults = self.shared.faults.lock().expect("lock");
        self.shared
            .checksum_delay_release
            .store(delay.is_none(), Ordering::SeqCst);
        faults.checksum_delay = delay;
    }

    fn set_stop_after_checksum(&self, flag: Option<Arc<AtomicBool>>) {
        self.shared.faults.lock().expect("lock").stop_after_checksum = flag;
    }

    fn set_find_status(&self, root: &[u8], status: u8, stderr: &[u8]) {
        let ov = FindOverride {
            status,
            stderr: stderr.to_vec(),
            truncate_stdout: false,
        };
        self.shared
            .faults
            .lock()
            .expect("lock")
            .find_status
            .insert(root.to_vec(), ov);
    }

    fn set_find_status_truncated(&self, root: &[u8], status: u8, stderr: &[u8]) {
        let ov = FindOverride {
            status,
            stderr: stderr.to_vec(),
            truncate_stdout: true,
        };
        self.shared
            .faults
            .lock()
            .expect("lock")
            .find_status
            .insert(root.to_vec(), ov);
    }

    fn set_transport_fail_after(&self, count: Option<usize>) {
        self.shared
            .faults
            .lock()
            .expect("lock")
            .transport_fail_after = count;
    }

    fn map_to_disk(&self, input: &[u8]) -> Vec<u8> {
        let aliases = self.shared.faults.lock().expect("lock").aliases.clone();
        map_to_disk(input, &self.shared.disk_storage, &aliases)
    }
}

impl Drop for FakePhone {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.stall_release.store(true, Ordering::SeqCst);
        self.shared
            .silent_find_release
            .store(true, Ordering::SeqCst);
        self.shared
            .checksum_delay_release
            .store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1));
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

fn write_disk_file(disk_path: &[u8], data: &[u8], modified: u64) {
    let path = PathBuf::from(OsString::from_vec(disk_path.to_vec()));
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    let mut file = File::create(&path).expect("create file");
    file.write_all(data).expect("write file");
    file.set_modified(UNIX_EPOCH + Duration::from_secs(modified))
        .expect("set mtime");
}

fn create_shims(shim_dir: &Path, internal_disk: &Path) -> OsString {
    let orig_path = std::env::var_os("PATH").unwrap_or_default();

    let real_readlink = find_in_path("readlink", &orig_path, shim_dir).expect("real readlink");
    let readlink_script = format!(
        "#!/bin/sh\nif [ \"$1\" = \"-f\" ] && [ \"$2\" = \"/sdcard\" ]; then\n  printf '%s\\n' {}\n  exit 0\nfi\nexec {} \"$@\"\n",
        sh_quote(internal_disk.as_os_str().as_bytes()),
        sh_quote(real_readlink.as_os_str().as_bytes()),
    );
    write_executable(&shim_dir.join("readlink"), &readlink_script);

    let stat_script = if cfg!(target_os = "macos") {
        let bsd_stat = Path::new("/usr/bin/stat");
        let real_stat = if bsd_stat.is_file() {
            bsd_stat.to_path_buf()
        } else {
            find_in_path("stat", &orig_path, shim_dir).expect("real stat")
        };
        let q = sh_quote(real_stat.as_os_str().as_bytes());
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"-c\" ] && [ \"$2\" = '//%s/%Y/%n' ]; then\n  shift 2\n  exec {q} -f '//%z/%m/%N' \"$@\"\nfi\nexec {q} \"$@\"\n"
        )
    } else {
        let real_stat = find_in_path("stat", &orig_path, shim_dir).expect("real stat");
        format!(
            "#!/bin/sh\nexec {} \"$@\"\n",
            sh_quote(real_stat.as_os_str().as_bytes())
        )
    };
    write_executable(&shim_dir.join("stat"), &stat_script);

    let sha_script = if let Some(real_sha) = find_in_path("sha256sum", &orig_path, shim_dir) {
        format!(
            "#!/bin/sh\nexec {} \"$@\"\n",
            sh_quote(real_sha.as_os_str().as_bytes())
        )
    } else {
        let real_shasum = find_in_path("shasum", &orig_path, shim_dir).expect("real shasum");
        format!(
            "#!/bin/sh\nexec {} -a 256 \"$@\"\n",
            sh_quote(real_shasum.as_os_str().as_bytes())
        )
    };
    write_executable(&shim_dir.join("sha256sum"), &sha_script);

    let mut path_env = OsString::from(shim_dir.as_os_str());
    path_env.push(":");
    path_env.push(&orig_path);
    path_env
}

fn find_in_path(name: &str, orig_path: &OsStr, skip_dir: &Path) -> Option<PathBuf> {
    let skip = fs::canonicalize(skip_dir).ok();
    for dir in std::env::split_paths(orig_path) {
        if skip
            .as_ref()
            .is_some_and(|s| fs::canonicalize(&dir).ok().as_ref() == Some(s))
        {
            continue;
        }
        let candidate = dir.join(name);
        if fs::metadata(&candidate)
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        {
            return Some(candidate);
        }
    }
    None
}

fn write_executable(path: &Path, script: &str) {
    fs::write(path, script).expect("write shim");
    let mut perms = fs::metadata(path).expect("shim meta").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).expect("chmod shim");
}

fn sh_quote(bytes: &[u8]) -> String {
    let mut out = String::from("'");
    for &b in bytes {
        if b == b'\'' {
            out.push_str("'\\''");
        } else {
            out.push(b as char);
        }
    }
    out.push('\'');
    out
}

fn replace_all_pairs(input: &[u8], pairs: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    if pairs.is_empty() {
        return input.to_vec();
    }
    let mut sorted: Vec<(&[u8], &[u8])> = pairs
        .iter()
        .map(|(a, b)| (a.as_slice(), b.as_slice()))
        .collect();
    sorted.sort_by_key(|(from, _)| std::cmp::Reverse(from.len()));
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if let Some(&(from, to)) = sorted
            .iter()
            .find(|&&(from, _)| !from.is_empty() && input[i..].starts_with(from))
        {
            out.extend_from_slice(to);
            i += from.len();
        } else {
            out.push(input[i]);
            i += 1;
        }
    }
    out
}

fn replace_bytes(input: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    if from.is_empty() {
        return input.to_vec();
    }
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i..].starts_with(from) {
            out.extend_from_slice(to);
            i += from.len();
        } else {
            out.push(input[i]);
            i += 1;
        }
    }
    out
}

fn map_to_disk(input: &[u8], disk_storage: &[u8], aliases: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let aliased = replace_all_pairs(input, aliases);
    replace_bytes(&aliased, PHONE_STORAGE, disk_storage)
}

fn map_to_phone(input: &[u8], disk_storage: &[u8], aliases: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let unmapped = replace_bytes(input, disk_storage, PHONE_STORAGE);
    let reversed: Vec<(Vec<u8>, Vec<u8>)> = aliases
        .iter()
        .map(|(p, d)| (d.clone(), p.clone()))
        .collect();
    replace_all_pairs(&unmapped, &reversed)
}

fn handle_connection(mut stream: TcpStream, shared: &Shared) -> io::Result<()> {
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let _ = stream.set_nodelay(true);

    let Some(req) = read_request(&mut stream)? else {
        return Ok(());
    };
    if req == b"host:devices-l" {
        let body = format!(
            "{SERIAL}\tdevice usb:1-1 product:fake model:Test_Phone device:fake transport_id:1\n"
        );
        stream.write_all(b"OKAY")?;
        write_hex_block(&mut stream, body.as_bytes())?;
        return stream.flush();
    }
    let Some(serial) = req.strip_prefix(b"host:transport:") else {
        stream.write_all(b"FAIL")?;
        write_hex_block(&mut stream, b"unknown host command")?;
        return stream.flush();
    };
    if let Some(reason) = check_transport(shared, serial) {
        stream.write_all(b"FAIL")?;
        write_hex_block(&mut stream, reason.as_bytes())?;
        return stream.flush();
    }
    stream.write_all(b"OKAY")?;
    stream.flush()?;

    let Some(service) = read_request(&mut stream)? else {
        return Ok(());
    };
    if let Some(command) = service.strip_prefix(b"shell,v2,raw:") {
        handle_shell(&mut stream, shared, command)
    } else if service == b"sync:" {
        handle_sync(&mut stream, shared)
    } else {
        stream.write_all(b"FAIL")?;
        write_hex_block(&mut stream, b"unsupported service")?;
        stream.flush()
    }
}

fn check_transport(shared: &Shared, serial: &[u8]) -> Option<String> {
    if serial != SERIAL.as_bytes() {
        return Some(format!(
            "device '{}' not found",
            String::from_utf8_lossy(serial)
        ));
    }
    let mut faults = shared.faults.lock().expect("lock");
    match faults.transport_fail_after {
        Some(0) => Some(format!("device '{SERIAL}' not found")),
        Some(n) => {
            faults.transport_fail_after = Some(n - 1);
            None
        }
        None => None,
    }
}

fn handle_shell(stream: &mut TcpStream, shared: &Shared, command: &[u8]) -> io::Result<()> {
    stream.write_all(b"OKAY")?;
    stream.flush()?;

    let (aliases, find_root) = {
        let faults = shared.faults.lock().expect("lock");
        let root = extract_find_root(command);
        (faults.aliases.clone(), root)
    };
    let (cut_find, silent_find, checksum_delay, stop_after_checksum, override_status) = {
        let mut faults = shared.faults.lock().expect("lock");
        let (cut, silent, ov) = match find_root.as_deref() {
            Some(root) => (
                faults.cut_find_root.contains(root),
                faults.silent_find_root.contains(root),
                faults.find_status.get(root).cloned(),
            ),
            None => (false, false, None),
        };
        let (delay, stop_after) = if is_checksum_command(command) {
            (faults.checksum_delay, faults.stop_after_checksum.take())
        } else {
            (None, None)
        };
        (cut, silent, delay, stop_after, ov)
    };

    if silent_find {
        wait_bounded(shared, &shared.silent_find_release, Duration::from_secs(5));
        return Ok(());
    }
    if let Some(delay) = checksum_delay {
        wait_bounded(shared, &shared.checksum_delay_release, delay);
    }

    let mapped = map_to_disk(command, &shared.disk_storage, &aliases);
    let output = Command::new("sh")
        .arg("-c")
        .arg(OsStr::from_bytes(&mapped))
        .env("PATH", &shared.shim_path)
        .output()?;

    let stdout = map_to_phone(&output.stdout, &shared.disk_storage, &aliases);
    let stderr = map_to_phone(&output.stderr, &shared.disk_storage, &aliases);

    if cut_find {
        let half = stdout.len() / 2;
        send_shell_packet(stream, 1, &stdout[..half])?;
        return stream.flush();
    }

    let (out_bytes, status, final_stderr) = match override_status {
        Some(ov) => {
            let bytes = if ov.truncate_stdout {
                &stdout[..stdout.len() / 2]
            } else {
                stdout.as_slice()
            };
            (bytes, ov.status, ov.stderr)
        }
        None => (
            stdout.as_slice(),
            output.status.code().unwrap_or(1) as u8,
            stderr,
        ),
    };
    if !out_bytes.is_empty() {
        send_shell_packet(stream, 1, out_bytes)?;
    }
    if !final_stderr.is_empty() {
        send_shell_packet(stream, 2, &final_stderr)?;
    }
    send_shell_packet(stream, 3, &[status])?;
    stream.flush()?;
    if let Some(flag) = stop_after_checksum {
        flag.store(true, Ordering::SeqCst);
    }
    Ok(())
}

fn handle_sync(stream: &mut TcpStream, shared: &Shared) -> io::Result<()> {
    stream.write_all(b"OKAY")?;
    stream.flush()?;

    loop {
        let mut head = [0u8; 8];
        match stream.read_exact(&mut head) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e),
        }
        let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        // Real adbd rejects long RECV paths and closes without reading the path bytes.
        if &head[..4] == b"RECV" && len > adb::MAX_PATH {
            shared
                .faults
                .lock()
                .expect("lock")
                .recv_log
                .push(vec![b'?'; len.min(adb::MAX_PATH + 1)]);
            send_sync_packet(stream, b"FAIL", b"path too long")?;
            return stream.flush();
        }
        let mut path = vec![0u8; len];
        stream.read_exact(&mut path)?;
        if &head[..4] != b"RECV" {
            send_sync_packet(stream, b"FAIL", b"unsupported sync command")?;
            stream.flush()?;
            continue;
        }

        let (aliases, refused, drop_halfway, stall_halfway, corrupt) = {
            let mut faults = shared.faults.lock().expect("lock");
            faults.recv_log.push(path.clone());
            let refused = faults.refuse_recv.get(&path).cloned();
            let drop_halfway = faults.drop_halfway.as_deref() == Some(path.as_slice());
            let stall_halfway = faults.stall_halfway.as_deref() == Some(path.as_slice());
            let once = faults.corrupt_once.remove(&path);
            let always = faults.corrupt_always.contains(&path);
            (
                faults.aliases.clone(),
                refused,
                drop_halfway,
                stall_halfway,
                once || always,
            )
        };

        if let Some(reason) = refused {
            send_sync_packet(stream, b"FAIL", reason.as_bytes())?;
            stream.flush()?;
            continue;
        }

        let disk = map_to_disk(&path, &shared.disk_storage, &aliases);
        let mut data = match fs::read(OsStr::from_bytes(&disk)) {
            Ok(bytes) => bytes,
            Err(e) => {
                send_sync_packet(stream, b"FAIL", e.to_string().as_bytes())?;
                stream.flush()?;
                continue;
            }
        };

        if drop_halfway {
            let half = data.len() / 2;
            for chunk in data[..half].chunks(MAX_CHUNK) {
                send_sync_packet(stream, b"DATA", chunk)?;
            }
            return stream.flush();
        }

        if stall_halfway {
            let half = data.len() / 2;
            for chunk in data[..half].chunks(MAX_CHUNK) {
                send_sync_packet(stream, b"DATA", chunk)?;
            }
            stream.flush()?;
            wait_bounded(shared, &shared.stall_release, Duration::from_secs(5));
            return Ok(());
        }

        if corrupt && !data.is_empty() {
            data[0] ^= 0xFF;
        }
        for chunk in data.chunks(MAX_CHUNK) {
            send_sync_packet(stream, b"DATA", chunk)?;
        }
        stream.write_all(b"DONE")?;
        stream.write_all(&0u32.to_le_bytes())?;
        stream.flush()?;
    }
}

fn read_request(stream: &mut TcpStream) -> io::Result<Option<Vec<u8>>> {
    let mut size = [0u8; 4];
    match stream.read_exact(&mut size) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = std::str::from_utf8(&size)
        .ok()
        .and_then(|s| usize::from_str_radix(s, 16).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad hex length"))?;
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body)?;
    Ok(Some(body))
}

fn write_hex_block(stream: &mut TcpStream, body: &[u8]) -> io::Result<()> {
    let header = format!("{:04x}", body.len());
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)
}

fn send_shell_packet(stream: &mut TcpStream, id: u8, data: &[u8]) -> io::Result<()> {
    stream.write_all(&[id])?;
    stream.write_all(&(data.len() as u32).to_le_bytes())?;
    stream.write_all(data)
}

fn send_sync_packet(stream: &mut TcpStream, tag: &[u8; 4], data: &[u8]) -> io::Result<()> {
    stream.write_all(tag)?;
    stream.write_all(&(data.len() as u32).to_le_bytes())?;
    stream.write_all(data)
}

fn wait_bounded(shared: &Shared, release: &AtomicBool, max: Duration) {
    let deadline = Instant::now() + max.min(Duration::from_secs(5));
    while Instant::now() < deadline
        && !shared.stop.load(Ordering::SeqCst)
        && !release.load(Ordering::SeqCst)
    {
        thread::sleep(Duration::from_millis(25));
    }
}

fn is_checksum_command(command: &[u8]) -> bool {
    command.starts_with(b"for f in ")
        && command.ends_with(b"; do sha256sum < \"$f\" || echo unreadable; done")
}

/// Extracts the single-quoted root path from `find '<root>' ...`.
fn extract_find_root(command: &[u8]) -> Option<Vec<u8>> {
    let rest = command.strip_prefix(b"find '")?;
    let mut out = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        if rest[i..].starts_with(b"'\\''") {
            out.push(b'\'');
            i += 4;
        } else if rest[i] == b'\'' {
            return Some(out);
        } else {
            out.push(rest[i]);
            i += 1;
        }
    }
    None
}

fn collect_files(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut found = Vec::new();
    if root.exists() {
        walk_files(root, root, &mut found);
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

fn walk_files(base: &Path, dir: &Path, found: &mut Vec<(String, Vec<u8>)>) {
    for entry in fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            walk_files(base, &path, found);
        } else {
            let rel = path
                .strip_prefix(base)
                .expect("strip prefix")
                .to_string_lossy()
                .replace('\\', "/");
            let data = fs::read(&path).expect("read copied file");
            found.push((rel, data));
        }
    }
}

fn read_catalog_map(folder: &Path) -> HashMap<String, String> {
    let text = fs::read_to_string(folder.join("catalog.jsonl")).expect("read catalog");
    let mut map = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let val: Value = serde_json::from_str(line).expect("catalog json");
        let phone = val["phone"].as_str().expect("phone").to_string();
        let local = val["local"].as_str().expect("local").to_string();
        map.insert(phone, local);
    }
    map
}

fn read_report(folder: &Path) -> Value {
    let text = fs::read_to_string(folder.join("last-report.json")).expect("read report");
    serde_json::from_str(&text).expect("report json")
}

fn file_mtime_secs(path: &Path) -> u64 {
    fs::metadata(path)
        .expect("meta")
        .modified()
        .expect("mtime")
        .duration_since(UNIX_EPOCH)
        .expect("after epoch")
        .as_secs()
}

fn run_binary(server: SocketAddr, args: &[&OsStr]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_moota-cli"))
        .arg("--server")
        .arg(server.to_string())
        .arg("--serial")
        .arg(SERIAL)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn moota-cli");

    let mut child_out = child.stdout.take().expect("stdout");
    let mut child_err = child.stderr.take().expect("stderr");
    let out_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = child_out.read_to_end(&mut buf);
        buf
    });
    let err_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = child_err.read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("moota-cli timed out");
        }
        thread::sleep(Duration::from_millis(10));
    };

    Output {
        status,
        stdout: out_handle.join().expect("stdout join"),
        stderr: err_handle.join().expect("stderr join"),
    }
}

fn assert_no_part_files(folder: &Path) {
    let leftover: Vec<String> = collect_files(folder)
        .into_iter()
        .map(|(rel, _)| rel)
        .filter(|rel| {
            let name = rel.rsplit('/').next().unwrap_or(rel);
            name.starts_with("moota-") && name.ends_with(".part")
        })
        .collect();
    assert!(leftover.is_empty(), "leftover part files: {leftover:?}");
}

fn pattern_bytes(len: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 31 + 17) % 251) as u8).collect()
}

#[test]
fn a_full_copy_matches_bytes_and_dates() {
    let phone = FakePhone::start();
    let big = pattern_bytes(2 * MAX_CHUNK + 12345);
    phone.put(b"/storage/emulated/0/empty.txt", b"", 1_700_000_001);
    phone.put(
        b"/storage/emulated/0/small.txt",
        b"hello phone",
        1_700_000_002,
    );
    phone.put(b"/storage/emulated/0/sub/big.bin", &big, 1_700_000_003);

    let dest = TempDir::new().unwrap();
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    let report = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    assert_eq!(report.copied, 3);
    assert!(report.failed.is_empty());

    let files = collect_files(&dest.path().join("Files"));
    assert_eq!(
        files,
        vec![
            ("Internal storage/empty.txt".to_string(), Vec::new()),
            (
                "Internal storage/small.txt".to_string(),
                b"hello phone".to_vec()
            ),
            ("Internal storage/sub/big.bin".to_string(), big),
        ]
    );
    assert_eq!(
        file_mtime_secs(&dest.path().join("Files/Internal storage/empty.txt")),
        1_700_000_001
    );
    assert_eq!(
        file_mtime_secs(&dest.path().join("Files/Internal storage/small.txt")),
        1_700_000_002
    );
    assert_eq!(
        file_mtime_secs(&dest.path().join("Files/Internal storage/sub/big.bin")),
        1_700_000_003
    );
}

#[test]
fn b_second_run_copies_nothing_and_sends_no_recv() {
    let phone = FakePhone::start();
    phone.put(b"/storage/emulated/0/a.txt", b"alpha", 1_700_000_010);
    phone.put(b"/storage/emulated/0/b.txt", b"beta", 1_700_000_020);

    let dest = TempDir::new().unwrap();
    let scan1 = backup::scan(&phone.server(), phone.serial()).unwrap();
    let report1 = backup::run(
        &phone.server(),
        &test_phone(),
        &scan1,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(report1.copied, 2);

    phone.clear_recv_log();
    let scan2 = backup::scan(&phone.server(), phone.serial()).unwrap();
    let report2 = backup::run(
        &phone.server(),
        &test_phone(),
        &scan2,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(report2.copied, 0);
    assert_eq!(report2.already_had, 2);
    assert!(phone.recv_log().is_empty());
}

#[test]
fn c_changed_file_keeps_all_older_versions() {
    let phone = FakePhone::start();
    let dest = TempDir::new().unwrap();

    phone.put(
        b"/storage/emulated/0/note.txt",
        b"version one",
        1_700_000_001,
    );
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();

    phone.put(
        b"/storage/emulated/0/note.txt",
        b"version two!",
        1_700_000_002,
    );
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();

    phone.put(
        b"/storage/emulated/0/note.txt",
        b"version three!!",
        1_700_000_003,
    );
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();

    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/note.txt")).unwrap(),
        b"version three!!"
    );
    let older: Vec<Vec<u8>> = collect_files(&dest.path().join("Older versions"))
        .into_iter()
        .map(|(_, data)| data)
        .collect();
    assert_eq!(older.len(), 2);
    assert!(older.contains(&b"version one".to_vec()));
    assert!(older.contains(&b"version two!".to_vec()));
}

#[test]
fn d_dropped_connection_leaves_no_half_file_and_rerun_finishes() {
    let phone = FakePhone::start();
    let big = pattern_bytes(200_000);
    phone.put(b"/storage/emulated/0/small.bin", b"small", 1_700_000_001);
    phone.put(b"/storage/emulated/0/big.bin", &big, 1_700_000_002);
    phone.set_drop_halfway(Some(b"/storage/emulated/0/big.bin"));

    let dest = TempDir::new().unwrap();
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    let err = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap_err();
    assert!(err
        .chain()
        .any(|c| matches!(c.downcast_ref::<adb::Error>(), Some(adb::Error::Lost(_)))));
    assert_eq!(read_report(dest.path())["finished"], Value::Bool(false));
    assert!(!dest.path().join("Files/Internal storage/big.bin").exists());
    assert_no_part_files(dest.path());

    phone.set_drop_halfway(None);
    let report = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    assert!(report.failed.is_empty());
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/small.bin")).unwrap(),
        b"small"
    );
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/big.bin")).unwrap(),
        big
    );
}

#[test]
fn e_corrupted_transfers_are_retried_or_rejected() {
    let phone = FakePhone::start();
    phone.put(
        b"/storage/emulated/0/always_bad.bin",
        b"always true bytes",
        1_700_000_001,
    );
    phone.put(
        b"/storage/emulated/0/once_bad.bin",
        b"once true bytes",
        1_700_000_002,
    );
    phone.put(
        b"/storage/emulated/0/good.bin",
        b"good bytes",
        1_700_000_003,
    );
    phone.set_corrupt_always(b"/storage/emulated/0/always_bad.bin");
    phone.set_corrupt_once(b"/storage/emulated/0/once_bad.bin");

    let dest = TempDir::new().unwrap();
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    let report = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.failed[0].path, "/storage/emulated/0/always_bad.bin");

    let catalog = read_catalog_map(dest.path());
    assert!(!catalog.contains_key("/storage/emulated/0/always_bad.bin"));
    assert!(!dest
        .path()
        .join("Files/Internal storage/always_bad.bin")
        .exists());
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/once_bad.bin")).unwrap(),
        b"once true bytes"
    );
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/good.bin")).unwrap(),
        b"good bytes"
    );
}

#[test]
fn f_refused_file_is_reported_and_others_are_copied() {
    let phone = FakePhone::start();
    phone.put(b"/storage/emulated/0/ok1.txt", b"one", 1_700_000_001);
    phone.put(b"/storage/emulated/0/secret.txt", b"hidden", 1_700_000_002);
    phone.put(b"/storage/emulated/0/ok2.txt", b"two", 1_700_000_003);
    phone.refuse_recv(b"/storage/emulated/0/secret.txt", "Permission denied");

    let dest = TempDir::new().unwrap();
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    let report = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.failed[0].path, "/storage/emulated/0/secret.txt");
    assert!(report.failed[0].reason.contains("Permission denied"));

    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/ok1.txt")).unwrap(),
        b"one"
    );
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/ok2.txt")).unwrap(),
        b"two"
    );
    assert!(!dest
        .path()
        .join("Files/Internal storage/secret.txt")
        .exists());
}

#[test]
fn g_awkward_and_case_only_names_each_get_their_own_copy() {
    let phone = FakePhone::start();
    let entries: &[(&[u8], &[u8])] = &[
        (&b"/storage/emulated/0/it's.txt"[..], &b"single quote"[..]),
        (
            &b"/storage/emulated/0/say \"hi\".txt"[..],
            &b"double quote"[..],
        ),
        (
            &b"/storage/emulated/0/line1\nline2.txt"[..],
            &b"newline"[..],
        ),
        ("/storage/emulated/0/emoji 😀.txt".as_bytes(), &b"emoji"[..]),
        (
            &b"/storage/emulated/0/cost $HOME `id`.txt"[..],
            &b"shell meta"[..],
        ),
        (&b"/storage/emulated/0/-dash.txt"[..], &b"leading dash"[..]),
        (
            &b"/storage/emulated/0/ space.txt"[..],
            &b"leading space"[..],
        ),
        (
            &b"/storage/emulated/0/bad<>:\"\\|?*.txt"[..],
            &b"windows forbidden"[..],
        ),
    ];
    for (i, (path, data)) in entries.iter().enumerate() {
        phone.put(path, data, 1_700_000_010 + i as u64);
    }
    phone.put_aliased(
        b"/storage/emulated/0/A.jpg",
        "emulated/0/__case_upper.jpg",
        b"UPPER",
        1_700_000_100,
    );
    phone.put_aliased(
        b"/storage/emulated/0/a.jpg",
        "emulated/0/__case_lower.jpg",
        b"lower",
        1_700_000_101,
    );

    let dest = TempDir::new().unwrap();
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    let report = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    assert!(report.failed.is_empty());
    assert_eq!(report.copied, entries.len() + 2);

    let catalog = read_catalog_map(dest.path());
    assert_eq!(catalog.len(), entries.len() + 2);
    let mut expected: Vec<(String, Vec<u8>)> = entries
        .iter()
        .map(|(p, d)| (String::from_utf8_lossy(p).into_owned(), d.to_vec()))
        .collect();
    expected.push(("/storage/emulated/0/A.jpg".to_string(), b"UPPER".to_vec()));
    expected.push(("/storage/emulated/0/a.jpg".to_string(), b"lower".to_vec()));

    let mut locals = HashSet::new();
    for (phone_path, data) in expected {
        let local = catalog
            .get(&phone_path)
            .unwrap_or_else(|| panic!("missing {phone_path} in catalog"));
        assert!(locals.insert(local.clone()), "duplicate local path {local}");
        let mut target = dest.path().join("Files");
        target.extend(local.split('/'));
        assert_eq!(
            fs::read(&target).unwrap(),
            data,
            "mismatch for {phone_path}"
        );
    }
}

#[test]
fn h_cut_listing_and_killed_internal_find_are_errors() {
    let phone = FakePhone::start();
    phone.add_sd_card("CARD1");
    phone.put(b"/storage/emulated/0/a.txt", b"aaa", 1_700_000_001);
    phone.put(b"/storage/CARD1/b.txt", b"bbb", 1_700_000_002);

    phone.set_cut_find(INTERNAL_ROOT, true);
    let err = backup::scan(&phone.server(), phone.serial()).unwrap_err();
    assert!(err
        .chain()
        .any(|c| matches!(c.downcast_ref::<adb::Error>(), Some(adb::Error::Lost(_)))));

    phone.set_cut_find(INTERNAL_ROOT, false);
    phone.set_cut_find(b"/storage/CARD1", true);
    let err = backup::scan(&phone.server(), phone.serial()).unwrap_err();
    assert!(err
        .chain()
        .any(|c| matches!(c.downcast_ref::<adb::Error>(), Some(adb::Error::Lost(_)))));

    phone.set_cut_find(b"/storage/CARD1", false);
    phone.set_find_status(
        INTERNAL_ROOT,
        137,
        b"find: /storage/emulated/0/Android: Permission denied\n",
    );
    assert!(backup::scan(&phone.server(), phone.serial()).is_err());
}

#[test]
fn i_unreadable_sd_card_is_skipped_while_others_copy() {
    let phone = FakePhone::start();
    phone.add_sd_card("BADCARD");
    phone.add_sd_card("GOODCARD");
    phone.put(
        b"/storage/emulated/0/internal.txt",
        b"internal",
        1_700_000_001,
    );
    phone.put(b"/storage/BADCARD/partial.txt", b"partial", 1_700_000_002);
    phone.put(b"/storage/GOODCARD/card.txt", b"card data", 1_700_000_003);
    phone.set_find_status(b"/storage/BADCARD", 137, b"Killed\n");

    let dest = TempDir::new().unwrap();
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    assert!(scan
        .skipped
        .iter()
        .any(|l| l.contains("BADCARD") && l.contains("137")));
    assert!(!scan.refused.iter().any(|l| l.contains("BADCARD")));
    assert!(!scan
        .files
        .iter()
        .any(|f| f.path.starts_with(b"/storage/BADCARD")));

    let report = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    assert!(report
        .skipped
        .iter()
        .any(|l| l.contains("BADCARD") && l.contains("137")));
    assert!(!report.refused.iter().any(|l| l.contains("BADCARD")));
    let saved = read_report(dest.path());
    assert!(saved["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v.as_str().is_some_and(|s| s.contains("BADCARD"))));
    assert_eq!(
        collect_files(&dest.path().join("Files")),
        vec![
            (
                "Internal storage/internal.txt".to_string(),
                b"internal".to_vec()
            ),
            (
                "SD card GOODCARD/card.txt".to_string(),
                b"card data".to_vec()
            ),
        ]
    );
}

#[test]
fn j_transport_failure_after_refusal_ends_as_lost_connection() {
    let phone = FakePhone::start();
    phone.put(b"/storage/emulated/0/ok1.txt", b"one", 1_700_000_001);
    phone.put(b"/storage/emulated/0/refused.txt", b"no", 1_700_000_002);
    phone.put(b"/storage/emulated/0/ok2.txt", b"two", 1_700_000_003);
    phone.refuse_recv(b"/storage/emulated/0/refused.txt", "Permission denied");

    let dest = TempDir::new().unwrap();
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    // Let the first sync connection run, then fail the next transport (after refused.txt closes sync).
    phone.set_transport_fail_after(Some(1));
    let err = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap_err();
    assert!(err
        .chain()
        .any(|c| matches!(c.downcast_ref::<adb::Error>(), Some(adb::Error::Lost(_)))));

    let report = read_report(dest.path());
    assert_eq!(report["finished"], Value::Bool(false));
    let failed = report["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["path"], "/storage/emulated/0/refused.txt");
    assert_no_part_files(dest.path());
}

#[test]
fn k_user_unfinished_folder_survives_untouched() {
    let phone = FakePhone::start();
    phone.put(b"/storage/emulated/0/a.txt", b"alpha", 1_700_000_001);
    phone.put(b"/storage/emulated/0/b.txt", b"beta", 1_700_000_002);

    let dest = TempDir::new().unwrap();
    let user_dir = dest.path().join("Unfinished");
    fs::create_dir_all(&user_dir).unwrap();
    fs::write(user_dir.join("0"), b"user zero").unwrap();
    fs::write(user_dir.join("keep.txt"), b"user keep").unwrap();

    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    let report = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    assert_eq!(report.copied, 2);
    assert_eq!(
        collect_files(&user_dir),
        vec![
            ("0".to_string(), b"user zero".to_vec()),
            ("keep.txt".to_string(), b"user keep".to_vec()),
        ]
    );
}

#[test]
fn l_binary_prints_reconnect_advice_only_when_connection_was_lost() {
    let phone = FakePhone::start();
    phone.put(
        b"/storage/emulated/0/big.bin",
        &pattern_bytes(200_000),
        1_700_000_001,
    );

    let dest = TempDir::new().unwrap();
    phone.set_drop_halfway(Some(b"/storage/emulated/0/big.bin"));
    let lost_out = run_binary(
        phone.addr(),
        &[OsStr::new("backup"), dest.path().as_os_str()],
    );
    assert!(!lost_out.status.success());
    let lost_err = String::from_utf8_lossy(&lost_out.stderr);
    assert!(lost_err.contains(RECONNECT), "stderr was: {lost_err}");

    phone.set_drop_halfway(None);
    let tmp = TempDir::new().unwrap();
    let file_as_dest = tmp.path().join("already-a-file");
    fs::write(&file_as_dest, b"not a directory").unwrap();
    let local_out = run_binary(
        phone.addr(),
        &[OsStr::new("backup"), file_as_dest.as_os_str()],
    );
    assert!(!local_out.status.success());
    let local_err = String::from_utf8_lossy(&local_out.stderr);
    assert!(
        local_err.contains("the copy did not finish"),
        "stderr was: {local_err}"
    );
    assert!(!local_err.contains(RECONNECT), "stderr was: {local_err}");
}

#[test]
fn m_binary_exit_codes_for_skipped_card_and_ordinary_refused() {
    let phone = FakePhone::start();
    phone.add_sd_card("BADCARD");
    phone.put(b"/storage/emulated/0/ok.txt", b"ok", 1_700_000_001);
    phone.put(b"/storage/BADCARD/x.txt", b"x", 1_700_000_002);
    phone.set_find_status(b"/storage/BADCARD", 137, b"Killed\n");

    let scan_out = run_binary(phone.addr(), &[OsStr::new("scan")]);
    assert_eq!(scan_out.status.code(), Some(2));
    let scan_stdout = String::from_utf8_lossy(&scan_out.stdout);
    assert!(
        scan_stdout.contains("1 storage could not be listed and was not copied:"),
        "stdout: {scan_stdout}"
    );
    assert!(scan_stdout.contains("BADCARD"));
    assert!(
        !scan_stdout.contains("opened every folder"),
        "stdout: {scan_stdout}"
    );

    let dest1 = TempDir::new().unwrap();
    let backup_out = run_binary(
        phone.addr(),
        &[OsStr::new("backup"), dest1.path().as_os_str()],
    );
    assert_eq!(backup_out.status.code(), Some(2));
    let backup_stdout = String::from_utf8_lossy(&backup_out.stdout);
    assert!(
        backup_stdout.contains("1 storage could not be listed and was not copied:"),
        "stdout: {backup_stdout}"
    );
    assert!(backup_stdout.contains("BADCARD"));
    assert!(
        !backup_stdout.contains("opened every folder"),
        "stdout: {backup_stdout}"
    );

    let clean_phone = FakePhone::start();
    clean_phone.put(b"/storage/emulated/0/ok.txt", b"ok", 1_700_000_001);
    let dest_clean = TempDir::new().unwrap();
    let clean_out = run_binary(
        clean_phone.addr(),
        &[OsStr::new("backup"), dest_clean.path().as_os_str()],
    );
    assert_eq!(
        clean_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&clean_out.stderr)
    );
    assert!(String::from_utf8_lossy(&clean_out.stdout).contains("opened every folder"));

    let refused_phone = FakePhone::start();
    refused_phone.put(b"/storage/emulated/0/ok.txt", b"ok", 1_700_000_001);
    refused_phone.set_find_status(
        INTERNAL_ROOT,
        1,
        b"find: /storage/emulated/0/Android/data: Permission denied\n",
    );
    let dest2 = TempDir::new().unwrap();
    let ok_out = run_binary(
        refused_phone.addr(),
        &[OsStr::new("backup"), dest2.path().as_os_str()],
    );
    assert_eq!(
        ok_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&ok_out.stderr)
    );
}

#[test]
fn n_sd_card_killed_mid_record_is_skipped_and_others_copy() {
    let phone = FakePhone::start();
    phone.add_sd_card("BADCARD");
    phone.add_sd_card("GOODCARD");
    phone.put(
        b"/storage/emulated/0/internal.txt",
        b"internal",
        1_700_000_001,
    );
    phone.put(b"/storage/BADCARD/partial.txt", b"partial", 1_700_000_002);
    phone.put(b"/storage/GOODCARD/card.txt", b"card data", 1_700_000_003);
    phone.set_find_status_truncated(b"/storage/BADCARD", 137, b"Killed\n");

    let dest = TempDir::new().unwrap();
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    assert!(scan
        .skipped
        .iter()
        .any(|l| l.contains("BADCARD") && l.contains("137")));
    assert!(!scan.refused.iter().any(|l| l.contains("BADCARD")));

    let report = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    assert_eq!(
        collect_files(&dest.path().join("Files")),
        vec![
            (
                "Internal storage/internal.txt".to_string(),
                b"internal".to_vec()
            ),
            (
                "SD card GOODCARD/card.txt".to_string(),
                b"card data".to_vec()
            ),
        ]
    );

    phone.set_find_status_truncated(INTERNAL_ROOT, 137, b"Killed\n");
    let err = backup::scan(&phone.server(), phone.serial()).unwrap_err();
    assert!(format!("{err:#}").contains("137"), "err was: {err:#}");
}

#[test]
fn o_leftover_part_files_are_removed_without_touching_other_entries() {
    let phone = FakePhone::start();
    phone.put(b"/storage/emulated/0/a.txt", b"alpha", 1_700_000_001);

    let dest = TempDir::new().unwrap();
    let dir = dest.path().join("Unfinished");
    fs::create_dir_all(dir.join("moota-5.part")).unwrap();
    fs::write(dir.join("moota-0.part"), b"stale 0").unwrap();
    fs::write(dir.join("moota-17.part"), b"stale 17").unwrap();
    fs::write(dir.join("0"), b"user zero").unwrap();
    fs::write(dir.join("keep.txt"), b"user keep").unwrap();
    fs::write(dir.join("moota-x.part"), b"user x").unwrap();
    fs::write(dir.join("moota-1.part.txt"), b"user txt").unwrap();
    fs::write(dir.join("moota-5.part/inside.txt"), b"folder file").unwrap();

    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    let report = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    assert!(!dir.join("moota-0.part").exists());
    assert!(!dir.join("moota-17.part").exists());
    assert_eq!(
        collect_files(&dir),
        vec![
            ("0".to_string(), b"user zero".to_vec()),
            ("keep.txt".to_string(), b"user keep".to_vec()),
            ("moota-1.part.txt".to_string(), b"user txt".to_vec()),
            (
                "moota-5.part/inside.txt".to_string(),
                b"folder file".to_vec()
            ),
            ("moota-x.part".to_string(), b"user x".to_vec()),
        ]
    );
}

#[test]
fn p_invalid_utf8_and_percent_text_paths_stay_distinct() {
    let phone = FakePhone::start();
    phone.put_aliased(
        b"/storage/emulated/0/a\xffb",
        "emulated/0/__invalid_utf8",
        b"raw-bytes",
        1_700_000_001,
    );
    phone.put(b"/storage/emulated/0/a%FFb", b"percent-text", 1_700_000_002);

    let dest = TempDir::new().unwrap();
    let scan1 = backup::scan(&phone.server(), phone.serial()).unwrap();
    let report1 = backup::run(
        &phone.server(),
        &test_phone(),
        &scan1,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report1.finished);
    assert_eq!(report1.copied, 2);
    assert!(report1.failed.is_empty());

    let catalog = read_catalog_map(dest.path());
    assert_eq!(catalog.len(), 2);
    let literal_local = catalog
        .get("/storage/emulated/0/a%FFb")
        .expect("literal key");
    let (_, raw_local) = catalog
        .iter()
        .find(|(k, _)| k.starts_with("bytes:"))
        .expect("bytes key");
    assert_ne!(literal_local, raw_local);
    let mut literal_path = dest.path().join("Files");
    literal_path.extend(literal_local.split('/'));
    let mut raw_path = dest.path().join("Files");
    raw_path.extend(raw_local.split('/'));
    assert_eq!(fs::read(literal_path).unwrap(), b"percent-text");
    assert_eq!(fs::read(raw_path).unwrap(), b"raw-bytes");

    phone.clear_recv_log();
    let scan2 = backup::scan(&phone.server(), phone.serial()).unwrap();
    let report2 = backup::run(
        &phone.server(),
        &test_phone(),
        &scan2,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(report2.copied, 0);
    assert_eq!(report2.already_had, 2);
    assert!(phone.recv_log().is_empty());
    assert!(!dest.path().join("Older versions").exists());
}

#[test]
fn q_long_question_mark_names_are_shortened_and_kept_apart() {
    let phone = FakePhone::start();
    let path1 = format!("/storage/emulated/0/{}A.txt", "?".repeat(90));
    let path2 = format!("/storage/emulated/0/{}B.txt", "?".repeat(90));
    phone.put(path1.as_bytes(), b"first long", 1_700_000_001);
    phone.put(path2.as_bytes(), b"second long", 1_700_000_002);

    let dest = TempDir::new().unwrap();
    let scan1 = backup::scan(&phone.server(), phone.serial()).unwrap();
    let report1 = backup::run(
        &phone.server(),
        &test_phone(),
        &scan1,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report1.finished);
    assert_eq!(report1.copied, 2);
    assert!(report1.failed.is_empty());

    let catalog = read_catalog_map(dest.path());
    assert_eq!(catalog.len(), 2);
    let local1 = catalog.get(&path1).expect("path1");
    let local2 = catalog.get(&path2).expect("path2");
    assert_ne!(local1, local2);
    let mut file1 = dest.path().join("Files");
    file1.extend(local1.split('/'));
    let mut file2 = dest.path().join("Files");
    file2.extend(local2.split('/'));
    assert_eq!(fs::read(file1).unwrap(), b"first long");
    assert_eq!(fs::read(file2).unwrap(), b"second long");

    phone.clear_recv_log();
    let scan2 = backup::scan(&phone.server(), phone.serial()).unwrap();
    let report2 = backup::run(
        &phone.server(),
        &test_phone(),
        &scan2,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(report2.copied, 0);
    assert_eq!(report2.already_had, 2);
    assert!(phone.recv_log().is_empty());
    assert!(!dest.path().join("Older versions").exists());
}

#[test]
fn r_stalled_transfer_times_out_as_lost_and_rerun_finishes() {
    let phone = FakePhone::start();
    let big = pattern_bytes(200_000);
    phone.put(b"/storage/emulated/0/small.bin", b"small", 1_700_000_001);
    phone.put(b"/storage/emulated/0/big.bin", &big, 1_700_000_002);
    phone.set_stall_halfway(Some(b"/storage/emulated/0/big.bin"));

    let server = phone.server().with_quiet_limit(Duration::from_millis(250));
    let dest = TempDir::new().unwrap();
    let scan = backup::scan(&server, phone.serial()).unwrap();
    let started = Instant::now();
    let err = backup::run(
        &server,
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "took {:?}",
        started.elapsed()
    );
    assert!(err
        .chain()
        .any(|c| matches!(c.downcast_ref::<adb::Error>(), Some(adb::Error::Lost(_)))));
    assert_eq!(read_report(dest.path())["finished"], Value::Bool(false));
    assert!(!dest.path().join("Files/Internal storage/big.bin").exists());
    assert_no_part_files(dest.path());

    phone.set_stall_halfway(None);
    let report = backup::run(
        &server,
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    assert!(report.failed.is_empty());
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/small.bin")).unwrap(),
        b"small"
    );
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/big.bin")).unwrap(),
        big
    );
}

#[test]
fn s_silent_listing_times_out_as_lost() {
    let phone = FakePhone::start();
    phone.put(b"/storage/emulated/0/a.txt", b"alpha", 1_700_000_001);
    phone.set_silent_find(INTERNAL_ROOT, true);

    let server = phone
        .server()
        .with_command_quiet_limit(Duration::from_millis(250));
    let started = Instant::now();
    let err = backup::scan(&server, phone.serial()).unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "took {:?}",
        started.elapsed()
    );
    let lost = err
        .chain()
        .find_map(|c| c.downcast_ref::<adb::Error>())
        .expect("adb::Error");
    assert!(matches!(lost, adb::Error::Lost(_)), "got {lost:?}");
    assert!(
        lost.to_string().contains("stopped responding"),
        "got {lost}"
    );
}

#[test]
fn t_silent_checksum_times_out_as_lost_and_rerun_finishes() {
    let phone = FakePhone::start();
    phone.put(b"/storage/emulated/0/small.txt", b"small", 1_700_000_001);

    let dest = TempDir::new().unwrap();
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    phone.set_checksum_delay(Some(Duration::from_secs(5)));
    let server = phone
        .server()
        .with_command_quiet_limit(Duration::from_millis(250));
    let started = Instant::now();
    let err = backup::run(
        &server,
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "took {:?}",
        started.elapsed()
    );
    let lost = err
        .chain()
        .find_map(|c| c.downcast_ref::<adb::Error>())
        .expect("adb::Error");
    assert!(matches!(lost, adb::Error::Lost(_)), "got {lost:?}");
    assert!(
        lost.to_string().contains("stopped responding"),
        "got {lost}"
    );
    assert_eq!(read_report(dest.path())["finished"], Value::Bool(false));
    assert!(!dest
        .path()
        .join("Files/Internal storage/small.txt")
        .exists());
    assert_no_part_files(dest.path());

    phone.set_checksum_delay(None);
    let report = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    assert!(report.failed.is_empty());
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/small.txt")).unwrap(),
        b"small"
    );
}

#[test]
fn u_slow_checksum_for_big_file_gets_extra_time() {
    let phone = FakePhone::start();
    let big = pattern_bytes(200_000);
    phone.put(b"/storage/emulated/0/big.bin", &big, 1_700_000_001);

    let dest = TempDir::new().unwrap();
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    phone.set_checksum_delay(Some(Duration::from_secs(1)));
    let server = phone
        .server()
        .with_command_quiet_limit(Duration::from_millis(250))
        .with_checksum_speed(50_000);
    let report = backup::run(
        &server,
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    assert!(report.failed.is_empty());
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/big.bin")).unwrap(),
        big
    );
}

#[test]
fn v_long_path_is_skipped_without_stopping_or_reconnecting() {
    let folder = "ப".repeat(60); // 180 UTF-8 bytes (< 255)
    let nested = format!("/storage/emulated/0/a/{folder}/{folder}/{folder}/{folder}/{folder}/");
    let long_1025 = format!("{nested}{}a.txt", "ப".repeat(31));
    let exact_1024 = format!("{nested}{}.txt", "ப".repeat(31));
    assert_eq!(long_1025.len(), 1025);
    assert_eq!(exact_1024.len(), 1024);
    assert!(long_1025.split('/').all(|part| part.len() < 255));
    assert!(exact_1024.split('/').all(|part| part.len() < 255));

    let reason = "its path is too long for adb to send (1025 bytes, the limit is 1024)";
    let phone = FakePhone::start();
    phone.put_aliased(
        long_1025.as_bytes(),
        "emulated/0/__long_1025.txt",
        b"too long",
        1_700_000_001,
    );
    // An ordinary neighbour is used in backup::run because macOS caps whole paths at 1,024 bytes.
    phone.put(b"/storage/emulated/0/z.txt", b"ok bytes", 1_700_000_002);

    let dest = TempDir::new().unwrap();
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    let report = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.failed[0].path, long_1025);
    assert_eq!(report.failed[0].reason, reason);
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/z.txt")).unwrap(),
        b"ok bytes"
    );
    let sent = phone.recv_log();
    assert!(!sent.contains(&long_1025.as_bytes().to_vec()));
    assert!(sent.contains(&b"/storage/emulated/0/z.txt".to_vec()));

    let dest_bin = TempDir::new().unwrap();
    let out = run_binary(
        phone.addr(),
        &[OsStr::new("backup"), dest_bin.path().as_os_str()],
    );
    assert_eq!(
        out.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stdout.contains(reason), "stdout: {stdout}");
    assert!(!stdout.contains(RECONNECT), "stdout: {stdout}");
    assert!(!stderr.contains(RECONNECT), "stderr: {stderr}");

    // Test the 1,024 / 1,025 byte boundary directly over sync so macOS PATH_MAX cannot interfere.
    phone.put_aliased(
        exact_1024.as_bytes(),
        "emulated/0/__exact_1024.txt",
        b"exact 1024",
        1_700_000_003,
    );
    phone.clear_recv_log();
    let mut sync = phone.server().sync(phone.serial()).unwrap();
    let mut got = Vec::new();
    sync.receive(exact_1024.as_bytes(), |piece| {
        got.extend_from_slice(piece);
        Ok(())
    })
    .unwrap();
    assert_eq!(got, b"exact 1024");
    match sync.receive(long_1025.as_bytes(), |_| Ok(())) {
        Err(adb::Error::Refused(msg)) => assert_eq!(msg, reason),
        Ok(()) => panic!("expected Refused"),
        Err(other) => panic!("expected Refused, got {other:?}"),
    }
    assert_eq!(phone.recv_log(), vec![exact_1024.as_bytes().to_vec()]);
    drop(sync);

    // Fake phone must match adbd: FAIL "path too long" and close without reading the path.
    let mut raw = TcpStream::connect(phone.addr()).unwrap();
    raw.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    write_hex_block(&mut raw, format!("host:transport:{SERIAL}").as_bytes()).unwrap();
    let mut okay = [0u8; 4];
    raw.read_exact(&mut okay).unwrap();
    assert_eq!(&okay, b"OKAY");
    write_hex_block(&mut raw, b"sync:").unwrap();
    raw.read_exact(&mut okay).unwrap();
    assert_eq!(&okay, b"OKAY");
    let mut head = [0u8; 8];
    head[..4].copy_from_slice(b"RECV");
    head[4..].copy_from_slice(&1025u32.to_le_bytes());
    raw.write_all(&head).unwrap();
    raw.flush().unwrap();
    let mut fail_head = [0u8; 8];
    raw.read_exact(&mut fail_head).unwrap();
    assert_eq!(&fail_head[..4], b"FAIL");
    let fail_len =
        u32::from_le_bytes([fail_head[4], fail_head[5], fail_head[6], fail_head[7]]) as usize;
    let mut fail_body = vec![0u8; fail_len];
    raw.read_exact(&mut fail_body).unwrap();
    assert_eq!(&fail_body, b"path too long");
    let mut eof = [0u8; 1];
    assert_eq!(raw.read(&mut eof).unwrap(), 0);
    assert!(phone.recv_log().iter().any(|p| p.len() == 1025));
}

// macOS caps whole paths at 1,024 bytes, so a 1,024-byte phone path cannot fit inside a backup folder.
#[cfg(target_os = "macos")]
#[test]
fn w_exact_1024_byte_path_that_cannot_fit_locally_does_not_stop_backup() {
    let folder = "ப".repeat(60); // 180 UTF-8 bytes (< 255)
    let nested = format!("/storage/emulated/0/a/{folder}/{folder}/{folder}/{folder}/{folder}/");
    let exact_1024 = format!("{nested}{}.txt", "ப".repeat(31));
    assert_eq!(exact_1024.len(), 1024);
    assert!(exact_1024.split('/').all(|part| part.len() < 255));

    let reason =
        "its path is too long to save on this computer; a backup folder with a shorter path may help";
    let phone = FakePhone::start();
    phone.put_aliased(
        exact_1024.as_bytes(),
        "emulated/0/__exact_1024.txt",
        b"exact 1024",
        1_700_000_001,
    );
    phone.put(b"/storage/emulated/0/z.txt", b"ok bytes", 1_700_000_002);

    let dest = TempDir::new().unwrap();
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    let report1 = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report1.finished);
    assert_eq!(report1.copied, 1);
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/z.txt")).unwrap(),
        b"ok bytes"
    );
    assert_eq!(report1.failed.len(), 1);
    assert_eq!(report1.failed[0].path, exact_1024);
    assert_eq!(report1.failed[0].reason, reason);
    assert!(phone.recv_log().contains(&exact_1024.as_bytes().to_vec()));
    assert_no_part_files(dest.path());

    let report2 = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report2.finished);
    assert_eq!(report2.already_had, 1);
    assert_eq!(report2.copied, 0);
    assert_eq!(report2.failed.len(), 1);
    assert_eq!(report2.failed[0].path, exact_1024);
    assert_eq!(report2.failed[0].reason, reason);
    assert_no_part_files(dest.path());
}

#[test]
fn x_choosing_kinds_copies_only_those_and_second_run_picks_up_rest() {
    let phone = FakePhone::start();
    phone.put(b"/storage/emulated/0/p.jpg", b"photo1", 1_700_000_001);
    phone.put(b"/storage/emulated/0/v.mp4", b"video12", 1_700_000_002);
    phone.put(b"/storage/emulated/0/m.mp3", b"music123", 1_700_000_003);
    phone.put(b"/storage/emulated/0/d.pdf", b"doc123456", 1_700_000_004);
    phone.put(
        b"/storage/emulated/0/WhatsApp/c.bin",
        b"chat123456",
        1_700_000_005,
    );
    phone.put(b"/storage/emulated/0/o.xyz", b"other123456", 1_700_000_006);

    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    let missing = TempDir::new().unwrap();
    let empty_dest = missing.path().join("never-created");
    let err = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &[],
        &empty_dest,
        &mut |_| {},
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("at least one kind"));
    assert!(!empty_dest.exists());

    let dest = TempDir::new().unwrap();
    let report1 = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &[Kind::Music, Kind::Photos],
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report1.finished);
    assert_eq!(report1.found, 2);
    assert_eq!(report1.copied, 2);
    assert_eq!(report1.kinds, vec![Kind::Photos, Kind::Music]);
    assert_eq!(
        report1.left_out,
        vec![
            backup::KindTotal {
                kind: Kind::Videos,
                files: 1,
                bytes: 7,
            },
            backup::KindTotal {
                kind: Kind::Documents,
                files: 1,
                bytes: 9,
            },
            backup::KindTotal {
                kind: Kind::Chats,
                files: 1,
                bytes: 10,
            },
            backup::KindTotal {
                kind: Kind::Other,
                files: 1,
                bytes: 11,
            },
        ]
    );
    assert_eq!(
        collect_files(&dest.path().join("Files")),
        vec![
            ("Internal storage/m.mp3".to_string(), b"music123".to_vec()),
            ("Internal storage/p.jpg".to_string(), b"photo1".to_vec()),
        ]
    );

    phone.clear_recv_log();
    let report2 = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report2.finished);
    assert_eq!(report2.found, 6);
    assert_eq!(report2.already_had, 2);
    assert_eq!(report2.copied, 4);
    assert!(report2.left_out.is_empty());
    let sent = phone.recv_log();
    assert!(!sent.contains(&b"/storage/emulated/0/p.jpg".to_vec()));
    assert!(!sent.contains(&b"/storage/emulated/0/m.mp3".to_vec()));
    assert_eq!(sent.len(), 4);
    assert_eq!(collect_files(&dest.path().join("Files")).len(), 6);
}

#[test]
fn y_copies_in_kind_order() {
    let phone = FakePhone::start();
    phone.put(b"/storage/emulated/0/a.bin", b"other", 1_700_000_001);
    phone.put(b"/storage/emulated/0/b.txt", b"doc", 1_700_000_002);
    phone.put(b"/storage/emulated/0/c.mp3", b"music", 1_700_000_003);
    phone.put(b"/storage/emulated/0/d.mp4", b"video", 1_700_000_004);
    phone.put(b"/storage/emulated/0/e.jpg", b"photo", 1_700_000_005);
    phone.put(
        b"/storage/emulated/0/WhatsApp/f.jpg",
        b"chat",
        1_700_000_006,
    );

    let dest = TempDir::new().unwrap();
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    let report = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    let sent_kinds: Vec<Kind> = phone
        .recv_log()
        .into_iter()
        .map(|p| {
            let inside = p.strip_prefix(INTERNAL_ROOT).expect("internal prefix");
            let rel = format!("Internal storage{}", String::from_utf8_lossy(inside));
            kinds::kind_of(&rel)
        })
        .collect();
    assert_eq!(sent_kinds, Kind::ALL.to_vec());
}

#[test]
fn z_progress_starts_at_existing_is_monotonic_and_ends_at_total() {
    let phone = FakePhone::start();
    let photo = vec![b'p'; 100];
    let video = vec![b'v'; 120];
    let music = vec![b'm'; 140];
    let small_doc = vec![b'd'; 50];
    let grown_doc = vec![b'D'; 300];
    let other = vec![b'o'; 80];

    phone.put(b"/storage/emulated/0/photo.jpg", &photo, 1_700_000_001);
    phone.put(b"/storage/emulated/0/clip.mp4", &video, 1_700_000_002);
    phone.put(b"/storage/emulated/0/song.mp3", &music, 1_700_000_003);
    phone.put(b"/storage/emulated/0/grew.txt", &small_doc, 1_700_000_004);
    phone.put(b"/storage/emulated/0/misc.bin", &other, 1_700_000_005);

    let dest = TempDir::new().unwrap();
    let scan1 = backup::scan(&phone.server(), phone.serial()).unwrap();
    let report1 = backup::run(
        &phone.server(),
        &test_phone(),
        &scan1,
        &[Kind::Photos],
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(report1.copied, 1);

    // Scan while grew.txt is 50 bytes, then grow it to 300 bytes before copying.
    let scan2 = backup::scan(&phone.server(), phone.serial()).unwrap();
    let expected_total =
        (photo.len() + video.len() + music.len() + small_doc.len() + other.len()) as u64;
    phone.put(b"/storage/emulated/0/grew.txt", &grown_doc, 1_700_000_004);
    phone.refuse_recv(b"/storage/emulated/0/clip.mp4", "Permission denied");
    phone.set_corrupt_once(b"/storage/emulated/0/song.mp3");

    let mut events = Vec::new();
    let report2 = backup::run(
        &phone.server(),
        &test_phone(),
        &scan2,
        &Kind::ALL,
        dest.path(),
        &mut |p| events.push(p.clone()),
    )
    .unwrap();
    assert!(report2.finished);
    assert_eq!(report2.already_had, 1);
    assert_eq!(report2.copied, 3);
    assert_eq!(
        report2.copied_bytes,
        (music.len() + grown_doc.len() + other.len()) as u64
    );
    assert_eq!(report2.failed.len(), 1);
    assert_eq!(report2.failed[0].path, "/storage/emulated/0/clip.mp4");
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/grew.txt")).unwrap(),
        grown_doc
    );

    assert!(events.len() >= 2);
    assert_eq!(events[0].done_files, 1);
    assert_eq!(events[0].done_bytes, photo.len() as u64);
    assert_eq!(events[0].total_files, 5);
    assert_eq!(events[0].total_bytes, expected_total);
    assert_eq!(events[0].seconds_left, None);

    for pair in events.windows(2) {
        assert!(pair[1].done_files >= pair[0].done_files);
        assert!(pair[1].done_bytes >= pair[0].done_bytes);
    }
    for e in &events {
        assert_eq!(e.total_files, 5);
        assert_eq!(e.total_bytes, expected_total);
        assert!(e.done_files <= e.total_files);
        assert!(e.done_bytes <= e.total_bytes);
    }
    let last = events.last().expect("at least one event");
    assert_eq!(last.done_files, last.total_files);
    assert_eq!(last.done_bytes, last.total_bytes);
    assert_eq!(last.seconds_left, None);
}

#[test]
fn za_another_phones_folder_is_refused_without_touching_it() {
    let phone = FakePhone::start();
    phone.put(b"/storage/emulated/0/a.txt", b"alpha", 1_700_000_001);

    let dest = TempDir::new().unwrap();
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();

    let before = collect_files(dest.path());
    let other_phone = backup::Phone {
        serial: "OTHER999".to_string(),
        model: Some("Other Phone".to_string()),
    };
    let err = backup::run(
        &phone.server(),
        &other_phone,
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap_err();
    assert_eq!(
        format!("{err:#}"),
        "this folder holds the backup of another phone (Test Phone). Choose another folder"
    );
    assert_eq!(collect_files(dest.path()), before);

    // Without a model name, the error names the serial instead.
    let dest2 = TempDir::new().unwrap();
    let no_model_json =
        r#"{"formatVersion":1,"phone":{"serial":"SERIAL42","model":null},"backups":[]}"#;
    fs::write(dest2.path().join("moota.json"), no_model_json).unwrap();
    let err2 = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest2.path(),
        &mut |_| {},
    )
    .unwrap_err();
    assert_eq!(
        format!("{err2:#}"),
        "this folder holds the backup of another phone (SERIAL42). Choose another folder"
    );
    assert_eq!(
        collect_files(dest2.path()),
        vec![("moota.json".to_string(), no_model_json.as_bytes().to_vec())]
    );
}

#[test]
fn zb_newer_or_damaged_moota_json_is_refused_and_left_untouched() {
    let phone = FakePhone::start();
    phone.put(b"/storage/emulated/0/a.txt", b"alpha", 1_700_000_001);
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();

    let cases: &[(&[u8], &[&str])] = &[
        (
            br#"{"formatVersion":2,"phone":{"serial":"FAKE1234","model":null},"backups":[],"extra":true}"#,
            &["newer version"],
        ),
        (b"{not valid json", &["damaged", "choose another folder"]),
        (
            br#"{"formatVersion":1,"phone":"bad"}"#,
            &["damaged", "choose another folder"],
        ),
    ];

    for (raw, expected) in cases {
        let dest = TempDir::new().unwrap();
        fs::write(dest.path().join("moota.json"), raw).unwrap();
        let err = backup::run(
            &phone.server(),
            &test_phone(),
            &scan,
            &Kind::ALL,
            dest.path(),
            &mut |_| {},
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        for needle in *expected {
            assert!(msg.contains(needle), "expected {needle:?} in {msg:?}");
        }
        assert_eq!(
            collect_files(dest.path()),
            vec![("moota.json".to_string(), raw.to_vec())]
        );
    }
}

#[test]
fn zc_interrupted_run_records_unfinished_entry_and_next_run_adds_second() {
    let phone = FakePhone::start();
    let big = pattern_bytes(200_000);
    phone.put(b"/storage/emulated/0/small.bin", b"small", 1_700_000_001);
    phone.put(b"/storage/emulated/0/big.bin", &big, 1_700_000_002);
    phone.set_drop_halfway(Some(b"/storage/emulated/0/big.bin"));

    let dest = TempDir::new().unwrap();
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    let _ = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap_err();

    let info1 = backup::read_info(dest.path())
        .unwrap()
        .expect("moota.json exists");
    assert_eq!(info1.format_version, 1);
    assert_eq!(info1.phone, test_phone());
    assert_eq!(info1.backups.len(), 1);
    assert!(info1.backups[0].started > 0);
    assert!(info1.backups[0].ended.is_some());
    assert!(!info1.backups[0].finished);

    phone.set_drop_halfway(None);
    let report = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);

    let info2 = backup::read_info(dest.path())
        .unwrap()
        .expect("moota.json exists");
    assert_eq!(info2.backups.len(), 2);
    assert!(!info2.backups[0].finished);
    assert!(info2.backups[1].started > 0);
    assert!(info2.backups[1].ended.is_some());
    assert!(info2.backups[1].finished);

    // Adopting an earlier folder that has a catalog but no moota.json reuses copied files.
    fs::remove_file(dest.path().join("moota.json")).unwrap();
    assert_eq!(backup::read_info(dest.path()).unwrap(), None);
    let adopted = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(adopted.finished);
    assert_eq!(adopted.already_had, 2);
    assert_eq!(adopted.copied, 0);
    let info3 = backup::read_info(dest.path())
        .unwrap()
        .expect("moota.json recreated");
    assert_eq!(info3.backups.len(), 1);
    assert!(info3.backups[0].finished);
    assert_eq!(info3.backups[0].problems, 0);
}

#[test]
fn zd_stop_during_listing_returns_stopped_quickly() {
    let phone = FakePhone::start();
    phone.put(b"/storage/emulated/0/a.txt", b"alpha", 1_700_000_001);
    phone.set_silent_find(INTERNAL_ROOT, true);

    let stop = Arc::new(AtomicBool::new(false));
    let server = phone
        .server()
        .with_command_quiet_limit(Duration::from_secs(30))
        .with_stop(Arc::clone(&stop));
    let stop_bg = Arc::clone(&stop);
    let (tx, rx) = std::sync::mpsc::channel();
    let stopper = thread::spawn(move || {
        thread::sleep(Duration::from_millis(80));
        let _ = tx.send(Instant::now());
        stop_bg.store(true, Ordering::SeqCst);
    });

    let err = backup::scan(&server, phone.serial()).unwrap_err();
    let stopped_at = rx.recv().expect("stop time");
    let took = stopped_at.elapsed();
    stopper.join().unwrap();
    assert!(
        matches!(err.downcast_ref::<adb::Error>(), Some(adb::Error::Stopped)),
        "got {err:#}"
    );
    assert!(took < Duration::from_secs(1), "took {took:?}");

    phone.set_silent_find(INTERNAL_ROOT, false);
    let dest = TempDir::new().unwrap();
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    let report = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/a.txt")).unwrap(),
        b"alpha"
    );
}

#[test]
fn ze_stop_during_stalled_transfer_returns_stopped_and_rerun_finishes() {
    let phone = FakePhone::start();
    let photo = b"photo-one";
    let big = pattern_bytes(200_000);
    phone.put(b"/storage/emulated/0/a.jpg", photo, 1_700_000_001);
    phone.put(b"/storage/emulated/0/b.bin", &big, 1_700_000_002);
    phone.set_stall_halfway(Some(b"/storage/emulated/0/b.bin"));

    let dest = TempDir::new().unwrap();
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let server = phone
        .server()
        .with_quiet_limit(Duration::from_secs(30))
        .with_stop(Arc::clone(&stop));

    let (tx, rx) = std::sync::mpsc::channel();
    let mut stopper = None;
    let err = backup::run(
        &server,
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |p| {
            // Trigger after the stalled file's first half has arrived (second chunk of 200 KB).
            if stopper.is_none()
                && p.kind == Kind::Other
                && p.done_bytes > (photo.len() + MAX_CHUNK) as u64
            {
                let stop_bg = Arc::clone(&stop);
                let tx = tx.clone();
                stopper = Some(thread::spawn(move || {
                    thread::sleep(Duration::from_millis(50));
                    let _ = tx.send(Instant::now());
                    stop_bg.store(true, Ordering::SeqCst);
                }));
            }
        },
    )
    .unwrap_err();
    let stopped_at = rx.recv().expect("stop time");
    let took = stopped_at.elapsed();
    if let Some(handle) = stopper {
        handle.join().unwrap();
    }
    assert!(
        matches!(err.downcast_ref::<adb::Error>(), Some(adb::Error::Stopped)),
        "got {err:#}"
    );
    assert!(took < Duration::from_secs(1), "took {took:?}");
    assert_no_part_files(dest.path());
    assert_eq!(read_report(dest.path())["finished"], Value::Bool(false));
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/a.jpg")).unwrap(),
        photo
    );
    assert!(!dest.path().join("Files/Internal storage/b.bin").exists());
    let info1 = backup::read_info(dest.path()).unwrap().expect("moota.json");
    assert_eq!(info1.backups.len(), 1);
    assert!(!info1.backups[0].finished);
    assert!(info1.backups[0].ended.is_some());

    phone.set_stall_halfway(None);
    let report = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    assert_eq!(report.already_had, 1);
    assert_eq!(report.copied, 1);
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/a.jpg")).unwrap(),
        photo
    );
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/b.bin")).unwrap(),
        big
    );
}

#[test]
fn zf_stop_during_slow_checksum_returns_stopped_and_rerun_finishes() {
    let phone = FakePhone::start();
    let photo = b"photo-one";
    let other = b"other-two";
    phone.put(b"/storage/emulated/0/a.jpg", photo, 1_700_000_001);
    phone.put(b"/storage/emulated/0/b.bin", other, 1_700_000_002);

    let dest = TempDir::new().unwrap();
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let server = phone
        .server()
        .with_command_quiet_limit(Duration::from_secs(30))
        .with_stop(Arc::clone(&stop));

    let (tx, rx) = std::sync::mpsc::channel();
    let mut stopper = None;
    let total = (photo.len() + other.len()) as u64;
    let err = backup::run(
        &server,
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |p| {
            // Enable the slow checksum only after a.jpg has finished and b.bin's bytes arrived.
            if stopper.is_none() && p.kind == Kind::Other && p.done_bytes == total {
                phone.set_checksum_delay(Some(Duration::from_secs(5)));
                let stop_bg = Arc::clone(&stop);
                let tx = tx.clone();
                stopper = Some(thread::spawn(move || {
                    thread::sleep(Duration::from_millis(50));
                    let _ = tx.send(Instant::now());
                    stop_bg.store(true, Ordering::SeqCst);
                }));
            }
        },
    )
    .unwrap_err();
    let stopped_at = rx.recv().expect("stop time");
    let took = stopped_at.elapsed();
    phone.set_checksum_delay(None);
    if let Some(handle) = stopper {
        handle.join().unwrap();
    }
    assert!(
        matches!(err.downcast_ref::<adb::Error>(), Some(adb::Error::Stopped)),
        "got {err:#}"
    );
    assert!(took < Duration::from_secs(1), "took {took:?}");
    assert_no_part_files(dest.path());
    assert_eq!(read_report(dest.path())["finished"], Value::Bool(false));
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/a.jpg")).unwrap(),
        photo
    );
    assert!(!dest.path().join("Files/Internal storage/b.bin").exists());
    let info1 = backup::read_info(dest.path()).unwrap().expect("moota.json");
    assert_eq!(info1.backups.len(), 1);
    assert!(!info1.backups[0].finished);
    assert!(info1.backups[0].ended.is_some());

    let report = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    assert_eq!(report.already_had, 1);
    assert_eq!(report.copied, 1);
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/b.bin")).unwrap(),
        other
    );
}

#[test]
fn zg_stop_before_start_and_between_files() {
    let phone = FakePhone::start();
    phone.put(b"/storage/emulated/0/a.jpg", b"photo-one", 1_700_000_001);
    phone.put(b"/storage/emulated/0/b.bin", b"other-two", 1_700_000_002);

    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    let stop_before = Arc::new(AtomicBool::new(true));
    let server_before = phone.server().with_stop(stop_before);
    let dest_before = TempDir::new().unwrap();
    let err = backup::run(
        &server_before,
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest_before.path(),
        &mut |_| {},
    )
    .unwrap_err()
    .context("outer context");
    assert!(
        matches!(err.downcast_ref::<adb::Error>(), Some(adb::Error::Stopped)),
        "got {err:#}"
    );
    assert!(phone.recv_log().is_empty());
    assert!(collect_files(dest_before.path()).is_empty());

    let stop = Arc::new(AtomicBool::new(false));
    let server = phone.server().with_stop(Arc::clone(&stop));
    let dest = TempDir::new().unwrap();
    let err = backup::run(
        &server,
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |p| {
            if p.done_files == 1 {
                stop.store(true, Ordering::SeqCst);
            }
        },
    )
    .unwrap_err()
    .context("outer context");
    assert!(
        matches!(err.downcast_ref::<adb::Error>(), Some(adb::Error::Stopped)),
        "got {err:#}"
    );
    assert_no_part_files(dest.path());
    assert_eq!(read_report(dest.path())["finished"], Value::Bool(false));
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/a.jpg")).unwrap(),
        b"photo-one"
    );
    assert!(!dest.path().join("Files/Internal storage/b.bin").exists());
    assert!(!phone
        .recv_log()
        .contains(&b"/storage/emulated/0/b.bin".to_vec()));
    let info1 = backup::read_info(dest.path()).unwrap().expect("moota.json");
    assert_eq!(info1.backups.len(), 1);
    assert!(!info1.backups[0].finished);
    assert!(info1.backups[0].ended.is_some());

    let report = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    assert_eq!(report.already_had, 1);
    assert_eq!(report.copied, 1);
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/b.bin")).unwrap(),
        b"other-two"
    );
}

#[test]
fn zh_grown_early_file_never_exceeds_started_files_scanned_size() {
    let phone = FakePhone::start();
    let small_early = vec![b'e'; 100];
    let grown_early = vec![b'E'; 10_000];
    let later_big = vec![b'l'; 50_000];
    phone.put(
        b"/storage/emulated/0/early.jpg",
        &small_early,
        1_700_000_001,
    );
    phone.put(b"/storage/emulated/0/later.bin", &later_big, 1_700_000_002);

    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    let expected_total = (small_early.len() + later_big.len()) as u64;
    phone.put(
        b"/storage/emulated/0/early.jpg",
        &grown_early,
        1_700_000_001,
    );

    let dest = TempDir::new().unwrap();
    let mut events = Vec::new();
    let report = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |p| events.push(p.clone()),
    )
    .unwrap();
    assert!(report.finished);
    assert_eq!(report.copied, 2);
    assert_eq!(
        report.copied_bytes,
        (grown_early.len() + later_big.len()) as u64
    );
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/early.jpg")).unwrap(),
        grown_early
    );

    // Photos are copied before Other, so later.bin has not started during any Photos event.
    let mut saw_photo = false;
    for e in &events {
        if e.kind == Kind::Photos {
            saw_photo = true;
            assert!(
                e.done_bytes <= small_early.len() as u64,
                "grown early file pushed done_bytes to {}",
                e.done_bytes
            );
        }
        assert!(e.done_bytes <= expected_total);
    }
    assert!(saw_photo);
    for pair in events.windows(2) {
        assert!(pair[1].done_bytes >= pair[0].done_bytes);
        assert!(pair[1].done_files >= pair[0].done_files);
    }
    let last = events.last().expect("at least one event");
    assert_eq!(last.done_files, 2);
    assert_eq!(last.done_bytes, expected_total);
    assert_eq!(last.seconds_left, None);

    let info = backup::read_info(dest.path()).unwrap().expect("moota.json");
    assert!(info.backups[0].finished);
    assert_eq!(info.backups[0].problems, 0);
}

#[test]
fn zi_backup_record_counts_problems_and_cleans_only_our_json_temps() {
    let phone = FakePhone::start();
    phone.put(b"/storage/emulated/0/ok.txt", b"ok", 1_700_000_001);
    phone.put(b"/storage/emulated/0/secret.txt", b"hidden", 1_700_000_002);
    phone.refuse_recv(b"/storage/emulated/0/secret.txt", "Permission denied");

    let dest = TempDir::new().unwrap();
    fs::write(dest.path().join(".moota.json.123.0.tmp"), b"stale").unwrap();
    fs::write(dest.path().join(".last-report.json.9999.42.tmp"), b"stale").unwrap();

    let near_matches = [
        ".moota.json.123.0.tmp.bak",
        ".moota.json.123.0.1.tmp",
        ".moota.json.123.tmp",
        ".moota.json..0.tmp",
        ".moota.json.abc.0.tmp",
        "moota.json.123.0.tmp",
        ".catalog.jsonl.123.0.tmp",
    ];
    for name in near_matches {
        fs::write(dest.path().join(name), b"keep").unwrap();
    }
    let dir_match = dest.path().join(".moota.json.55.0.tmp");
    fs::create_dir_all(&dir_match).unwrap();
    fs::write(dir_match.join("inside.txt"), b"keep dir").unwrap();

    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    let report = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    assert_eq!(report.failed.len(), 1);

    let info = backup::read_info(dest.path()).unwrap().expect("moota.json");
    assert_eq!(info.backups.len(), 1);
    assert!(info.backups[0].finished);
    assert_eq!(info.backups[0].problems, 1);

    assert!(!dest.path().join(".moota.json.123.0.tmp").exists());
    assert!(!dest.path().join(".last-report.json.9999.42.tmp").exists());
    for name in near_matches {
        assert_eq!(
            fs::read(dest.path().join(name)).unwrap(),
            b"keep",
            "near match {name} should survive"
        );
    }
    assert_eq!(fs::read(dir_match.join("inside.txt")).unwrap(), b"keep dir");
}

fn run_with_guard<T: Send + 'static>(
    limit: Duration,
    stop: Arc<AtomicBool>,
    work: impl FnOnce() -> T + Send + 'static,
) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = thread::spawn(move || {
        let _ = tx.send(work());
    });
    match rx.recv_timeout(limit) {
        Ok(value) => {
            let _ = handle.join();
            value
        }
        Err(_) => {
            stop.store(true, Ordering::SeqCst);
            let _ = handle.join();
            panic!("operation did not finish within {limit:?}");
        }
    }
}

#[test]
fn zj_silent_phone_times_out_as_lost_even_with_unset_stop_flag() {
    let guard = Duration::from_secs(3);

    // Stalled transfer.
    let phone = FakePhone::start();
    let big = pattern_bytes(200_000);
    phone.put(b"/storage/emulated/0/big.bin", &big, 1_700_000_001);
    phone.set_stall_halfway(Some(b"/storage/emulated/0/big.bin"));
    let stop = Arc::new(AtomicBool::new(false));
    let server = phone
        .server()
        .with_quiet_limit(Duration::from_millis(250))
        .with_stop(Arc::clone(&stop));
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    let dest = TempDir::new().unwrap();
    let dest_path = dest.path().to_path_buf();
    let started = Instant::now();
    let err = run_with_guard(guard, stop, move || {
        backup::run(
            &server,
            &test_phone(),
            &scan,
            &Kind::ALL,
            &dest_path,
            &mut |_| {},
        )
        .unwrap_err()
    });
    assert!(started.elapsed() < Duration::from_secs(2));
    let lost = err
        .chain()
        .find_map(|c| c.downcast_ref::<adb::Error>())
        .expect("adb::Error");
    assert!(matches!(lost, adb::Error::Lost(_)), "got {lost:?}");
    assert!(lost.to_string().contains("stopped responding"));
    phone.set_stall_halfway(None);

    // Silent listing.
    let phone = FakePhone::start();
    phone.put(b"/storage/emulated/0/a.txt", b"alpha", 1_700_000_001);
    phone.set_silent_find(INTERNAL_ROOT, true);
    let stop = Arc::new(AtomicBool::new(false));
    let server = phone
        .server()
        .with_command_quiet_limit(Duration::from_millis(250))
        .with_stop(Arc::clone(&stop));
    let started = Instant::now();
    let err = run_with_guard(guard, stop, move || {
        backup::scan(&server, SERIAL).unwrap_err()
    });
    assert!(started.elapsed() < Duration::from_secs(2));
    let lost = err
        .chain()
        .find_map(|c| c.downcast_ref::<adb::Error>())
        .expect("adb::Error");
    assert!(matches!(lost, adb::Error::Lost(_)), "got {lost:?}");
    assert!(lost.to_string().contains("stopped responding"));
    phone.set_silent_find(INTERNAL_ROOT, false);

    // Silent checksum.
    let phone = FakePhone::start();
    phone.put(b"/storage/emulated/0/small.txt", b"small", 1_700_000_001);
    phone.set_checksum_delay(Some(Duration::from_secs(5)));
    let stop = Arc::new(AtomicBool::new(false));
    let server = phone
        .server()
        .with_command_quiet_limit(Duration::from_millis(250))
        .with_stop(Arc::clone(&stop));
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    let dest = TempDir::new().unwrap();
    let dest_path = dest.path().to_path_buf();
    let started = Instant::now();
    let err = run_with_guard(guard, stop, move || {
        backup::run(
            &server,
            &test_phone(),
            &scan,
            &Kind::ALL,
            &dest_path,
            &mut |_| {},
        )
        .unwrap_err()
    });
    assert!(started.elapsed() < Duration::from_secs(2));
    let lost = err
        .chain()
        .find_map(|c| c.downcast_ref::<adb::Error>())
        .expect("adb::Error");
    assert!(matches!(lost, adb::Error::Lost(_)), "got {lost:?}");
    assert!(lost.to_string().contains("stopped responding"));
    phone.set_checksum_delay(None);
}

#[test]
fn zk_backup_record_counts_refused_folders_and_skipped_storages() {
    // Refused folder.
    let phone = FakePhone::start();
    phone.put(b"/storage/emulated/0/ok.txt", b"ok", 1_700_000_001);
    phone.set_find_status(
        INTERNAL_ROOT,
        1,
        b"find: /storage/emulated/0/Android/data: Permission denied\n",
    );
    let dest1 = TempDir::new().unwrap();
    let scan1 = backup::scan(&phone.server(), phone.serial()).unwrap();
    assert_eq!(scan1.refused.len(), 1);
    let report1 = backup::run(
        &phone.server(),
        &test_phone(),
        &scan1,
        &Kind::ALL,
        dest1.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report1.finished);
    assert_eq!(report1.refused.len(), 1);
    let info1 = backup::read_info(dest1.path())
        .unwrap()
        .expect("moota.json");
    assert_eq!(info1.backups[0].problems, 1);

    // Skipped storage.
    let phone2 = FakePhone::start();
    phone2.add_sd_card("BADCARD");
    phone2.put(b"/storage/emulated/0/ok.txt", b"ok", 1_700_000_001);
    phone2.put(b"/storage/BADCARD/x.txt", b"x", 1_700_000_002);
    phone2.set_find_status(b"/storage/BADCARD", 137, b"Killed\n");
    let dest2 = TempDir::new().unwrap();
    let scan2 = backup::scan(&phone2.server(), phone2.serial()).unwrap();
    assert_eq!(scan2.skipped.len(), 1);
    let report2 = backup::run(
        &phone2.server(),
        &test_phone(),
        &scan2,
        &Kind::ALL,
        dest2.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report2.finished);
    assert_eq!(report2.skipped.len(), 1);
    let info2 = backup::read_info(dest2.path())
        .unwrap()
        .expect("moota.json");
    assert_eq!(info2.backups[0].problems, 1);
}

#[test]
fn zl_stop_after_checksum_keeps_nothing_from_that_batch() {
    let phone = FakePhone::start();
    phone.put(b"/storage/emulated/0/a.jpg", b"photo-a", 1_700_000_001);
    phone.put(b"/storage/emulated/0/b.jpg", b"photo-b", 1_700_000_002);

    let dest = TempDir::new().unwrap();
    let scan = backup::scan(&phone.server(), phone.serial()).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    phone.set_stop_after_checksum(Some(Arc::clone(&stop)));
    let server = phone.server().with_stop(stop);

    let err = backup::run(
        &server,
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap_err();
    assert!(
        matches!(err.downcast_ref::<adb::Error>(), Some(adb::Error::Stopped)),
        "got {err:#}"
    );
    assert_no_part_files(dest.path());
    assert!(!dest.path().join("Files/Internal storage/a.jpg").exists());
    assert!(!dest.path().join("Files/Internal storage/b.jpg").exists());
    assert_eq!(read_report(dest.path())["finished"], Value::Bool(false));
    let info1 = backup::read_info(dest.path()).unwrap().expect("moota.json");
    assert!(!info1.backups[0].finished);

    let report = backup::run(
        &phone.server(),
        &test_phone(),
        &scan,
        &Kind::ALL,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    assert_eq!(report.copied, 2);
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/a.jpg")).unwrap(),
        b"photo-a"
    );
    assert_eq!(
        fs::read(dest.path().join("Files/Internal storage/b.jpg")).unwrap(),
        b"photo-b"
    );
}
