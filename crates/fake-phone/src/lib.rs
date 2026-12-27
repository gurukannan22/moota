//! An in-memory invented Android phone that speaks the adb server protocol on every system.
//!
//! This crate is for tests and looking at the screens only; it is never shipped.
//! `unwrap` and `expect` are allowed throughout this crate.

use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const MAX_CHUNK: usize = 64 * 1024;
pub const MAX_PATH: usize = 1024;
pub const INTERNAL_ROOT: &[u8] = b"/storage/emulated/0";
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const STORAGE_CMD: &[u8] = b"readlink -f /sdcard; ls -1 /storage";
const FIND_PREFIX: &[u8] = b"find ";
const FIND_SUFFIX: &[u8] = b" -type f -exec stat -c '//%s/%Y/%n' {} +";
const CHECKSUM_PREFIX: &[u8] = b"for f in ";
const CHECKSUM_SUFFIX: &[u8] = b"; do sha256sum < \"$f\" || echo unreadable; done";

#[derive(Clone)]
struct FileEntry {
    data: Vec<u8>,
    modified: u64,
}

#[derive(Clone)]
struct FindOverride {
    status: u8,
    stderr: Vec<u8>,
    truncate_stdout: bool,
}

#[derive(Default)]
struct State {
    files: BTreeMap<Vec<u8>, FileEntry>,
    sd_cards: BTreeSet<String>,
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
    slow_chunk_delay: Option<Duration>,
}

struct Shared {
    serial: String,
    model: String,
    stop: AtomicBool,
    stall_release: AtomicBool,
    silent_find_release: AtomicBool,
    checksum_delay_release: AtomicBool,
    state: Mutex<State>,
}

pub struct FakePhone {
    addr: SocketAddr,
    shared: Arc<Shared>,
    accept_thread: Option<JoinHandle<()>>,
}

impl FakePhone {
    pub fn start() -> Self {
        let addr = "127.0.0.1:0".parse().expect("loopback address");
        Self::start_with(addr, "FAKE1234", "Test Phone").expect("start fake phone")
    }

    pub fn start_with(
        addr: SocketAddr,
        serial: impl Into<String>,
        model: impl Into<String>,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(addr)?;
        let bound = listener.local_addr()?;
        let shared = Arc::new(Shared {
            serial: serial.into(),
            model: model.into(),
            stop: AtomicBool::new(false),
            stall_release: AtomicBool::new(true),
            silent_find_release: AtomicBool::new(true),
            checksum_delay_release: AtomicBool::new(true),
            state: Mutex::new(State::default()),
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
        Ok(FakePhone {
            addr: bound,
            shared,
            accept_thread: Some(accept_thread),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn serial(&self) -> &str {
        &self.shared.serial
    }

    pub fn model(&self) -> &str {
        &self.shared.model
    }

    pub fn wait(&mut self) {
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }

    pub fn add_sd_card(&self, name: &str) {
        self.shared
            .state
            .lock()
            .expect("lock")
            .sd_cards
            .insert(name.to_string());
    }

    pub fn put(&self, phone_path: &[u8], data: &[u8], modified: u64) {
        self.shared.state.lock().expect("lock").files.insert(
            phone_path.to_vec(),
            FileEntry {
                data: data.to_vec(),
                modified,
            },
        );
    }

    pub fn recv_log(&self) -> Vec<Vec<u8>> {
        self.shared.state.lock().expect("lock").recv_log.clone()
    }

    pub fn clear_recv_log(&self) {
        self.shared.state.lock().expect("lock").recv_log.clear();
    }

    pub fn set_drop_halfway(&self, phone_path: Option<&[u8]>) {
        self.shared.state.lock().expect("lock").drop_halfway = phone_path.map(|p| p.to_vec());
    }

    pub fn set_stall_halfway(&self, phone_path: Option<&[u8]>) {
        self.shared
            .stall_release
            .store(phone_path.is_none(), Ordering::SeqCst);
        self.shared.state.lock().expect("lock").stall_halfway = phone_path.map(|p| p.to_vec());
    }

    pub fn set_corrupt_once(&self, phone_path: &[u8]) {
        self.shared
            .state
            .lock()
            .expect("lock")
            .corrupt_once
            .insert(phone_path.to_vec());
    }

    pub fn set_corrupt_always(&self, phone_path: &[u8]) {
        self.shared
            .state
            .lock()
            .expect("lock")
            .corrupt_always
            .insert(phone_path.to_vec());
    }

    pub fn refuse_recv(&self, phone_path: &[u8], reason: &str) {
        self.shared
            .state
            .lock()
            .expect("lock")
            .refuse_recv
            .insert(phone_path.to_vec(), reason.to_string());
    }

    pub fn set_cut_find(&self, root: &[u8], cut: bool) {
        let mut state = self.shared.state.lock().expect("lock");
        if cut {
            state.cut_find_root.insert(root.to_vec());
        } else {
            state.cut_find_root.remove(root);
        }
    }

    pub fn set_silent_find(&self, root: &[u8], silent: bool) {
        let mut state = self.shared.state.lock().expect("lock");
        if silent {
            state.silent_find_root.insert(root.to_vec());
        } else {
            state.silent_find_root.remove(root);
        }
        self.shared
            .silent_find_release
            .store(state.silent_find_root.is_empty(), Ordering::SeqCst);
    }

    pub fn set_checksum_delay(&self, delay: Option<Duration>) {
        let mut state = self.shared.state.lock().expect("lock");
        self.shared
            .checksum_delay_release
            .store(delay.is_none(), Ordering::SeqCst);
        state.checksum_delay = delay;
    }

    pub fn set_stop_after_checksum(&self, flag: Option<Arc<AtomicBool>>) {
        self.shared.state.lock().expect("lock").stop_after_checksum = flag;
    }

    pub fn set_find_status(&self, root: &[u8], status: u8, stderr: &[u8]) {
        let ov = FindOverride {
            status,
            stderr: stderr.to_vec(),
            truncate_stdout: false,
        };
        self.shared
            .state
            .lock()
            .expect("lock")
            .find_status
            .insert(root.to_vec(), ov);
    }

    pub fn set_find_status_truncated(&self, root: &[u8], status: u8, stderr: &[u8]) {
        let ov = FindOverride {
            status,
            stderr: stderr.to_vec(),
            truncate_stdout: true,
        };
        self.shared
            .state
            .lock()
            .expect("lock")
            .find_status
            .insert(root.to_vec(), ov);
    }

    pub fn set_transport_fail_after(&self, count: Option<usize>) {
        self.shared.state.lock().expect("lock").transport_fail_after = count;
    }

    pub fn set_slow_chunk_delay(&self, delay: Option<Duration>) {
        self.shared.state.lock().expect("lock").slow_chunk_delay = delay;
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

fn handle_connection(mut stream: TcpStream, shared: &Shared) -> io::Result<()> {
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let _ = stream.set_nodelay(true);

    let Some(req) = read_request(&mut stream)? else {
        return Ok(());
    };
    if req == b"host:devices-l" {
        let model = shared.model.replace(' ', "_");
        let body = format!(
            "{}\tdevice usb:1-1 product:fake model:{model} device:fake transport_id:1\n",
            shared.serial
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
    if serial != shared.serial.as_bytes() {
        return Some(format!(
            "device '{}' not found",
            String::from_utf8_lossy(serial)
        ));
    }
    let mut state = shared.state.lock().expect("lock");
    match state.transport_fail_after {
        Some(0) => Some(format!("device '{}' not found", shared.serial)),
        Some(n) => {
            state.transport_fail_after = Some(n - 1);
            None
        }
        None => None,
    }
}

enum ParsedCommand {
    Storage,
    Find(Vec<u8>),
    Checksums(Vec<Vec<u8>>),
}

fn parse_command(command: &[u8]) -> Result<ParsedCommand, Vec<u8>> {
    if command == STORAGE_CMD {
        return Ok(ParsedCommand::Storage);
    }
    if let Some(rest) = command
        .strip_prefix(FIND_PREFIX)
        .and_then(|s| s.strip_suffix(FIND_SUFFIX))
    {
        return parse_one_quoted_word(rest)
            .map(ParsedCommand::Find)
            .ok_or_else(|| b"unexpected find command\n".to_vec());
    }
    if let Some(rest) = command
        .strip_prefix(CHECKSUM_PREFIX)
        .and_then(|s| s.strip_suffix(CHECKSUM_SUFFIX))
    {
        return parse_quoted_words(rest)
            .map(ParsedCommand::Checksums)
            .ok_or_else(|| b"unexpected checksum command\n".to_vec());
    }
    let mut complaint = b"unexpected command: ".to_vec();
    complaint.extend_from_slice(command);
    complaint.push(b'\n');
    Err(complaint)
}

fn parse_one_quoted_word(input: &[u8]) -> Option<Vec<u8>> {
    let (word, rest) = take_quoted_word(input)?;
    rest.is_empty().then_some(word)
}

fn parse_quoted_words(input: &[u8]) -> Option<Vec<Vec<u8>>> {
    let mut words = Vec::new();
    let mut rest = input;
    loop {
        let (word, after) = take_quoted_word(rest)?;
        words.push(word);
        if after.is_empty() {
            return Some(words);
        }
        rest = after.strip_prefix(b" ")?;
    }
}

fn take_quoted_word(input: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    let mut rest = input.strip_prefix(b"'")?;
    let mut out = Vec::new();
    loop {
        if let Some(after) = rest.strip_prefix(b"'\\''") {
            out.push(b'\'');
            rest = after;
        } else if let Some(after) = rest.strip_prefix(b"'") {
            return Some((out, after));
        } else {
            let (&byte, after) = rest.split_first()?;
            out.push(byte);
            rest = after;
        }
    }
}

fn handle_shell(stream: &mut TcpStream, shared: &Shared, command: &[u8]) -> io::Result<()> {
    stream.write_all(b"OKAY")?;
    stream.flush()?;

    let parsed = match parse_command(command) {
        Ok(cmd) => cmd,
        Err(stderr) => {
            send_shell_packet(stream, 2, &stderr)?;
            send_shell_packet(stream, 3, &[1])?;
            return stream.flush();
        }
    };

    match parsed {
        ParsedCommand::Storage => {
            let sd_cards: Vec<String> = {
                let state = shared.state.lock().expect("lock");
                state.sd_cards.iter().cloned().collect()
            };
            let mut stdout = Vec::new();
            stdout.extend_from_slice(INTERNAL_ROOT);
            stdout.push(b'\n');
            stdout.extend_from_slice(b"emulated\n");
            stdout.extend_from_slice(b"self\n");
            for name in sd_cards {
                stdout.extend_from_slice(name.as_bytes());
                stdout.push(b'\n');
            }
            send_shell_packet(stream, 1, &stdout)?;
            send_shell_packet(stream, 3, &[0])?;
            stream.flush()
        }
        ParsedCommand::Find(root) => handle_find(stream, shared, &root),
        ParsedCommand::Checksums(paths) => handle_checksums(stream, shared, &paths),
    }
}

fn handle_find(stream: &mut TcpStream, shared: &Shared, root: &[u8]) -> io::Result<()> {
    let (cut_find, silent_find, override_status, stdout, exists) = {
        let state = shared.state.lock().expect("lock");
        let cut = state.cut_find_root.contains(root);
        let silent = state.silent_find_root.contains(root);
        let ov = state.find_status.get(root).cloned();
        let exists = root == INTERNAL_ROOT
            || root
                .strip_prefix(b"/storage/")
                .and_then(|rest| std::str::from_utf8(rest).ok())
                .is_some_and(|name| state.sd_cards.contains(name));
        let mut prefix = root.to_vec();
        if !prefix.ends_with(b"/") {
            prefix.push(b'/');
        }
        let mut out = Vec::new();
        if exists {
            for (path, entry) in &state.files {
                if path.starts_with(&prefix) {
                    out.extend_from_slice(b"//");
                    out.extend_from_slice(entry.data.len().to_string().as_bytes());
                    out.push(b'/');
                    out.extend_from_slice(entry.modified.to_string().as_bytes());
                    out.push(b'/');
                    out.extend_from_slice(path);
                    out.push(b'\n');
                }
            }
        }
        (cut, silent, ov, out, exists)
    };

    if silent_find {
        wait_bounded(shared, &shared.silent_find_release, Duration::from_secs(5));
        return Ok(());
    }
    if cut_find {
        let half = stdout.len() / 2;
        send_shell_packet(stream, 1, &stdout[..half])?;
        return stream.flush();
    }

    let (out_bytes, status, stderr) = match override_status {
        Some(ov) => {
            let bytes = if ov.truncate_stdout {
                &stdout[..stdout.len() / 2]
            } else {
                stdout.as_slice()
            };
            (bytes, ov.status, ov.stderr)
        }
        None if exists => (stdout.as_slice(), 0, Vec::new()),
        None => {
            let mut msg = b"find: ".to_vec();
            msg.extend_from_slice(root);
            msg.extend_from_slice(b": No such file or directory\n");
            (stdout.as_slice(), 1, msg)
        }
    };
    if !out_bytes.is_empty() {
        send_shell_packet(stream, 1, out_bytes)?;
    }
    if !stderr.is_empty() {
        send_shell_packet(stream, 2, &stderr)?;
    }
    send_shell_packet(stream, 3, &[status])?;
    stream.flush()
}

fn handle_checksums(stream: &mut TcpStream, shared: &Shared, paths: &[Vec<u8>]) -> io::Result<()> {
    let (checksum_delay, stop_after_checksum, stdout) = {
        let mut state = shared.state.lock().expect("lock");
        let delay = state.checksum_delay;
        let stop_after = state.stop_after_checksum.take();
        let mut out = Vec::new();
        for path in paths {
            match state.files.get(path) {
                Some(entry) => {
                    let digest = Sha256::digest(&entry.data);
                    for byte in digest {
                        out.push(hex_nibble(byte >> 4));
                        out.push(hex_nibble(byte & 0xf));
                    }
                    out.extend_from_slice(b"  -\n");
                }
                None => out.extend_from_slice(b"unreadable\n"),
            }
        }
        (delay, stop_after, out)
    };

    if let Some(delay) = checksum_delay {
        wait_bounded(shared, &shared.checksum_delay_release, delay);
    }
    if !stdout.is_empty() {
        send_shell_packet(stream, 1, &stdout)?;
    }
    // Set before the exit status, so the engine cannot finish the batch before it sees the stop.
    if let Some(flag) = stop_after_checksum {
        flag.store(true, Ordering::SeqCst);
    }
    send_shell_packet(stream, 3, &[0])?;
    stream.flush()
}

fn hex_nibble(value: u8) -> u8 {
    b"0123456789abcdef"[value as usize]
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
        if &head[..4] == b"RECV" && len > MAX_PATH {
            shared
                .state
                .lock()
                .expect("lock")
                .recv_log
                .push(vec![b'?'; len.min(MAX_PATH + 1)]);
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

        let (refused, drop_halfway, stall_halfway, corrupt, slow_delay, data) = {
            let mut state = shared.state.lock().expect("lock");
            state.recv_log.push(path.clone());
            let refused = state.refuse_recv.get(&path).cloned();
            let drop_halfway = state.drop_halfway.as_deref() == Some(path.as_slice());
            let stall_halfway = state.stall_halfway.as_deref() == Some(path.as_slice());
            let once = state.corrupt_once.remove(&path);
            let always = state.corrupt_always.contains(&path);
            let slow_delay = state.slow_chunk_delay;
            let data = state.files.get(&path).map(|e| e.data.clone());
            (
                refused,
                drop_halfway,
                stall_halfway,
                once || always,
                slow_delay,
                data,
            )
        };

        if let Some(reason) = refused {
            send_sync_packet(stream, b"FAIL", reason.as_bytes())?;
            stream.flush()?;
            continue;
        }
        let Some(mut data) = data else {
            send_sync_packet(stream, b"FAIL", b"No such file or directory")?;
            stream.flush()?;
            continue;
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
            if let Some(delay) = slow_delay {
                wait_bounded(shared, &shared.stop, delay);
                if shared.stop.load(Ordering::SeqCst) {
                    return Ok(());
                }
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_strict_single_quoted_words_and_rejects_malformed() {
        assert_eq!(
            parse_one_quoted_word(b"'/storage/emulated/0'"),
            Some(b"/storage/emulated/0".to_vec())
        );
        assert_eq!(
            parse_one_quoted_word(b"'it'\\''s $HOME'"),
            Some(b"it's $HOME".to_vec())
        );
        assert_eq!(parse_one_quoted_word(b"'a\xffb'"), Some(b"a\xffb".to_vec()));
        assert_eq!(parse_one_quoted_word(b""), None);
        assert_eq!(parse_one_quoted_word(b"'unterminated"), None);
        assert_eq!(parse_one_quoted_word(b"'a' 'b'"), None);
        assert_eq!(parse_one_quoted_word(b"unquoted"), None);

        assert_eq!(
            parse_quoted_words(b"'a' 'b'\\''c'"),
            Some(vec![b"a".to_vec(), b"b'c".to_vec()])
        );
        assert_eq!(parse_quoted_words(b"'a'  'b'"), None);
        assert_eq!(parse_quoted_words(b" 'a'"), None);
        assert_eq!(parse_quoted_words(b"'a' "), None);
        assert_eq!(parse_quoted_words(b""), None);
    }

    #[test]
    fn rejects_unknown_or_slightly_changed_commands() {
        assert!(matches!(
            parse_command(STORAGE_CMD),
            Ok(ParsedCommand::Storage)
        ));
        assert!(parse_command(b"readlink -f /sdcard; ls -1 /storage ").is_err());
        assert!(parse_command(b"find '/storage/emulated/0' -type f").is_err());
        assert!(parse_command(b"ls /sdcard").is_err());
        assert!(
            parse_command(b"for f in '/a'; do sha256sum \"$f\" || echo unreadable; done").is_err()
        );
    }
}
