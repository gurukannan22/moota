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
const OLD_FIND_PREFIX: &[u8] = b"find ";
const OLD_FIND_SUFFIX: &[u8] = b" -type f -exec stat -c '//%s/%Y/%n' {} +";
const FIND_PREFIX: &[u8] = b"{ s=$( { { find ";
const FIND_SUFFIX: &[u8] =
    br#" -type f -print0; echo $? >&3; } | xargs -0 -r -s 65536 sh -c 'stat -c "//%s/%Y/%n" "$@"; [ $? -le 1 ] || exit 255' sh >&4; } 3>&1 ); x=$?; } 4>&1; [ "${s:-255}" -gt 1 ] && exit "${s:-255}"; [ "$x" -eq 0 ] || exit 125; exit "$s""#;
const FIND_BATCH_BYTES: usize = 65_536;
const ARG_POINTER_BYTES: usize = 8;
const CHECKSUM_PREFIX: &[u8] = b"for f in ";
const CHECKSUM_SUFFIX: &[u8] = b"; do sha256sum < \"$f\" || echo unreadable; done";
const STAT_SIZE_PREFIX: &[u8] = b"for f in ";
const STAT_SIZE_SUFFIX: &[u8] = b"; do stat -c '%s' \"$f\" || echo unreadable; done";
const PM_LIST_CMD: &[u8] = b"pm list packages -3 --user 0";
const PM_PATH_PREFIX: &[u8] = b"pm path --user 0 ";
const DUMPSYS_PKG_PREFIX: &[u8] = b"dumpsys package ";
const CONTENT_QUERY_PREFIX: &[u8] = b"content query --uri ";
const CONTENT_READ_PREFIX: &[u8] = b"content read --uri ";
const CONTENT_READ_SUM_SUFFIX: &[u8] = b" | sha256sum";
const CANONICAL_ADDRESSES_URI: &str = "content://mms-sms/canonical-addresses";
const CONVERSATIONS_URI: &str = "content://mms-sms/conversations?simple=true";
const CALENDAR_ATTENDEES_URI: &str = "content://com.android.calendar/attendees";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Null,
    Int(i64),
    Text(String),
}

#[derive(Debug, Clone)]
pub enum ShellFault {
    /// Sends the given stdout, stderr, and exit status.
    Reply {
        stdout: Vec<u8>,
        stderr: Vec<u8>,
        status: u8,
    },
    /// Sends stdout and closes without an exit status frame.
    Cut { stdout: Vec<u8> },
    /// Sends the given stdout with status 0 and empty stderr.
    Stdout(Vec<u8>),
    /// Stays silent until the fake phone stops.
    Silent,
}

#[derive(Clone)]
struct FakeApp {
    version_code: Option<i64>,
    version_name: Option<String>,
    apks: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum TableChange {
    PutRow { columns: Vec<(String, Value)> },
    RemoveRow { id: i64 },
}

#[derive(Default)]
struct FakeTable {
    columns: HashSet<String>,
    rows: BTreeMap<i64, BTreeMap<String, Value>>,
    query_count: usize,
    scheduled: Vec<(usize, TableChange)>,
    keep_removing: bool,
    refuse_after_rows: Option<usize>,
    refuse_after_queries: Option<(usize, usize)>,
}

#[derive(Default)]
struct FakeItem {
    data: Vec<u8>,
    corrupt_once: bool,
    corrupt_always: bool,
}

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

#[derive(Clone)]
struct BatchFailure {
    after_batches: usize,
    stderr: Vec<u8>,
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
    argument_limit: Option<usize>,
    batch_failure: HashMap<Vec<u8>, BatchFailure>,
    transport_fail_after: Option<usize>,
    slow_chunk_delay: Option<Duration>,
    tables: HashMap<String, FakeTable>,
    items: HashMap<String, FakeItem>,
    refused_providers: HashSet<String>,
    cut_queries: HashSet<String>,
    query_log: Vec<Vec<u8>>,
    apps: BTreeMap<String, FakeApp>,
    pm_list_fault: Option<ShellFault>,
    pm_list_extra_lines: Vec<String>,
    pm_path_fault: HashMap<String, ShellFault>,
    pm_path_extra_lines: HashMap<String, Vec<String>>,
    dumpsys_fault: HashMap<String, ShellFault>,
    stat_fault: HashMap<Vec<u8>, ShellFault>,
    checksum_fault: HashMap<Vec<u8>, ShellFault>,
    stop_after_pm_path: HashMap<String, Arc<AtomicBool>>,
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

    pub fn set_argument_limit(&self, bytes: Option<usize>) {
        self.shared.state.lock().expect("lock").argument_limit = bytes;
    }

    pub fn set_batch_failure(&self, root: &[u8], after_batches: usize, stderr: &[u8]) {
        self.shared
            .state
            .lock()
            .expect("lock")
            .batch_failure
            .insert(
                root.to_vec(),
                BatchFailure {
                    after_batches,
                    stderr: stderr.to_vec(),
                },
            );
    }

    pub fn set_transport_fail_after(&self, count: Option<usize>) {
        self.shared.state.lock().expect("lock").transport_fail_after = count;
    }

    pub fn set_slow_chunk_delay(&self, delay: Option<Duration>) {
        self.shared.state.lock().expect("lock").slow_chunk_delay = delay;
    }

    pub fn put_row(&self, uri: &str, columns: &[(&str, Value)]) {
        let mut state = self.shared.state.lock().expect("lock");
        let table = state.tables.entry(uri.to_string()).or_default();
        insert_row(
            table,
            columns.iter().map(|(k, v)| ((*k).to_string(), v.clone())),
        );
    }

    pub fn remove_row(&self, uri: &str, id: i64) {
        let mut state = self.shared.state.lock().expect("lock");
        if let Some(table) = state.tables.get_mut(uri) {
            table.rows.remove(&id);
        }
    }

    pub fn put_item(&self, uri: &str, data: &[u8]) {
        self.shared.state.lock().expect("lock").items.insert(
            uri.to_string(),
            FakeItem {
                data: data.to_vec(),
                corrupt_once: false,
                corrupt_always: false,
            },
        );
    }

    pub fn refuse_provider(&self, uri: &str) {
        self.shared
            .state
            .lock()
            .expect("lock")
            .refused_providers
            .insert(uri.to_string());
    }

    pub fn refuse_provider_after_rows(&self, uri: &str, rows: usize) {
        let mut state = self.shared.state.lock().expect("lock");
        let table = state.tables.entry(uri.to_string()).or_default();
        table.refuse_after_rows = Some(rows);
    }

    pub fn refuse_provider_after_queries(&self, uri: &str, after_queries: usize, rows: usize) {
        let mut state = self.shared.state.lock().expect("lock");
        let table = state.tables.entry(uri.to_string()).or_default();
        table.refuse_after_queries = Some((after_queries, rows));
    }

    pub fn set_cut_query(&self, uri: &str, cut: bool) {
        let mut state = self.shared.state.lock().expect("lock");
        if cut {
            state.cut_queries.insert(uri.to_string());
        } else {
            state.cut_queries.remove(uri);
        }
    }

    pub fn after_queries(&self, uri: &str, count: usize, change: TableChange) {
        let mut state = self.shared.state.lock().expect("lock");
        let table = state.tables.entry(uri.to_string()).or_default();
        table.scheduled.push((count, change));
    }

    pub fn keep_removing_per_query(&self, uri: &str) {
        let mut state = self.shared.state.lock().expect("lock");
        let table = state.tables.entry(uri.to_string()).or_default();
        table.keep_removing = true;
    }

    pub fn corrupt_item_once(&self, uri: &str) {
        if let Some(item) = self.shared.state.lock().expect("lock").items.get_mut(uri) {
            item.corrupt_once = true;
        }
    }

    pub fn corrupt_item_always(&self, uri: &str) {
        if let Some(item) = self.shared.state.lock().expect("lock").items.get_mut(uri) {
            item.corrupt_always = true;
        }
    }

    pub fn query_log(&self) -> Vec<Vec<u8>> {
        self.shared.state.lock().expect("lock").query_log.clone()
    }

    pub fn put_app(
        &self,
        package: &str,
        version_code: Option<i64>,
        version_name: Option<&str>,
        apks: &[(&str, &[u8])],
    ) {
        let mut state = self.shared.state.lock().expect("lock");
        let mut paths = Vec::with_capacity(apks.len());
        for &(path, data) in apks {
            state.files.insert(
                path.as_bytes().to_vec(),
                FileEntry {
                    data: data.to_vec(),
                    modified: 0,
                },
            );
            paths.push(path.to_string());
        }
        state.apps.insert(
            package.to_string(),
            FakeApp {
                version_code,
                version_name: version_name.map(str::to_string),
                apks: paths,
            },
        );
    }

    pub fn remove_app(&self, package: &str) {
        let mut state = self.shared.state.lock().expect("lock");
        if let Some(app) = state.apps.remove(package) {
            for path in app.apks {
                state.files.remove(path.as_bytes());
            }
        }
    }

    pub fn set_pm_list_fault(&self, fault: Option<ShellFault>) {
        self.shared.state.lock().expect("lock").pm_list_fault = fault;
    }

    pub fn set_pm_list_extra_lines(&self, lines: Vec<String>) {
        self.shared.state.lock().expect("lock").pm_list_extra_lines = lines;
    }

    pub fn set_pm_path_fault(&self, package: &str, fault: Option<ShellFault>) {
        let mut state = self.shared.state.lock().expect("lock");
        match fault {
            Some(fault) => {
                state.pm_path_fault.insert(package.to_string(), fault);
            }
            None => {
                state.pm_path_fault.remove(package);
            }
        }
    }

    pub fn set_pm_path_extra_lines(&self, package: &str, lines: Vec<String>) {
        let mut state = self.shared.state.lock().expect("lock");
        if lines.is_empty() {
            state.pm_path_extra_lines.remove(package);
        } else {
            state.pm_path_extra_lines.insert(package.to_string(), lines);
        }
    }

    pub fn set_dumpsys_fault(&self, package: &str, fault: Option<ShellFault>) {
        let mut state = self.shared.state.lock().expect("lock");
        match fault {
            Some(fault) => {
                state.dumpsys_fault.insert(package.to_string(), fault);
            }
            None => {
                state.dumpsys_fault.remove(package);
            }
        }
    }

    pub fn set_stat_fault(&self, path: &[u8], fault: Option<ShellFault>) {
        let mut state = self.shared.state.lock().expect("lock");
        match fault {
            Some(fault) => {
                state.stat_fault.insert(path.to_vec(), fault);
            }
            None => {
                state.stat_fault.remove(path);
            }
        }
    }

    pub fn set_checksum_fault(&self, path: &[u8], fault: Option<ShellFault>) {
        let mut state = self.shared.state.lock().expect("lock");
        match fault {
            Some(fault) => {
                state.checksum_fault.insert(path.to_vec(), fault);
            }
            None => {
                state.checksum_fault.remove(path);
            }
        }
    }

    pub fn set_stop_after_pm_path(&self, package: &str, flag: Option<Arc<AtomicBool>>) {
        let mut state = self.shared.state.lock().expect("lock");
        match flag {
            Some(flag) => {
                state.stop_after_pm_path.insert(package.to_string(), flag);
            }
            None => {
                state.stop_after_pm_path.remove(package);
            }
        }
    }
}

fn insert_row(table: &mut FakeTable, columns: impl IntoIterator<Item = (String, Value)>) {
    let mut id = None;
    let mut map = BTreeMap::new();
    for (name, value) in columns {
        table.columns.insert(name.clone());
        if name == "_id" {
            let Value::Int(v) = value else {
                panic!("_id column must be Value::Int");
            };
            id = Some(v);
        }
        map.insert(name, value);
    }
    let id = id.expect("put_row requires an _id column");
    table.rows.insert(id, map);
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

enum WhereClause {
    LessOrEqual {
        id_col: String,
        max: i64,
    },
    Equal {
        id_col: String,
        target: i64,
    },
    ColumnEqual(String, i64),
    LessOrEqualAndNull {
        id_col: String,
        max: i64,
        col: String,
    },
}

enum ParsedCommand {
    Storage,
    OldFind(Vec<u8>),
    Find(Vec<u8>),
    Checksums(Vec<Vec<u8>>),
    StatSizes(Vec<Vec<u8>>),
    PmListPackages,
    PmPath(String),
    DumpsysPackage(String),
    ContentQuery {
        uri: String,
        projection: Vec<String>,
        where_clause: Option<WhereClause>,
        sort: String,
    },
    ContentRead {
        uri: String,
        hash: bool,
    },
}

fn parse_command(command: &[u8]) -> Result<ParsedCommand, Vec<u8>> {
    if command == STORAGE_CMD {
        return Ok(ParsedCommand::Storage);
    }
    if command == PM_LIST_CMD {
        return Ok(ParsedCommand::PmListPackages);
    }
    if let Some(rest) = command.strip_prefix(PM_PATH_PREFIX) {
        return parse_one_quoted_word(rest)
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .map(ParsedCommand::PmPath)
            .ok_or_else(|| b"unexpected pm path command\n".to_vec());
    }
    if let Some(rest) = command.strip_prefix(DUMPSYS_PKG_PREFIX) {
        return parse_one_quoted_word(rest)
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .map(ParsedCommand::DumpsysPackage)
            .ok_or_else(|| b"unexpected dumpsys package command\n".to_vec());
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
        .strip_prefix(OLD_FIND_PREFIX)
        .and_then(|s| s.strip_suffix(OLD_FIND_SUFFIX))
    {
        return parse_one_quoted_word(rest)
            .map(ParsedCommand::OldFind)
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
    if let Some(rest) = command
        .strip_prefix(STAT_SIZE_PREFIX)
        .and_then(|s| s.strip_suffix(STAT_SIZE_SUFFIX))
    {
        return parse_quoted_words(rest)
            .map(ParsedCommand::StatSizes)
            .ok_or_else(|| b"unexpected stat command\n".to_vec());
    }
    if let Some(cmd) = parse_content_query(command) {
        return Ok(cmd);
    }
    if let Some(cmd) = parse_content_read(command) {
        return Ok(cmd);
    }
    let mut complaint = b"unexpected command: ".to_vec();
    complaint.extend_from_slice(command);
    complaint.push(b'\n');
    Err(complaint)
}

fn parse_content_query(command: &[u8]) -> Option<ParsedCommand> {
    let rest = command.strip_prefix(CONTENT_QUERY_PREFIX)?;
    let (uri_bytes, rest) = take_quoted_word(rest)?;
    let uri = std::str::from_utf8(&uri_bytes).ok()?.to_string();
    let rest = rest.strip_prefix(b" --user 0 --projection ")?;
    let (proj_bytes, rest) = take_quoted_word(rest)?;
    let proj_text = std::str::from_utf8(&proj_bytes).ok()?;
    let projection: Vec<String> = proj_text.split(':').map(str::to_string).collect();
    if projection.is_empty() || projection.iter().any(String::is_empty) {
        return None;
    }
    let (where_clause, rest) = if let Some(after_where) = rest.strip_prefix(b" --where ") {
        let (where_bytes, after) = take_quoted_word(after_where)?;
        let where_text = std::str::from_utf8(&where_bytes).ok()?;
        (Some(parse_where(where_text)?), after)
    } else {
        (None, rest)
    };
    let rest = rest.strip_prefix(b" --sort ")?;
    let (sort_bytes, rest) = take_quoted_word(rest)?;
    if !rest.is_empty() {
        return None;
    }
    let sort = std::str::from_utf8(&sort_bytes).ok()?.to_string();
    Some(ParsedCommand::ContentQuery {
        uri,
        projection,
        where_clause,
        sort,
    })
}

fn is_plain_column(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_id_column(name: &str) -> bool {
    if name == "_id" {
        return true;
    }
    name.strip_suffix("._id").is_some_and(is_plain_column)
}

fn parse_where(clause: &str) -> Option<WhereClause> {
    if let Some((lhs, rhs)) = clause.split_once("<=") {
        if !is_id_column(lhs) {
            return None;
        }
        if let Some((num_text, col_part)) = rhs.split_once(" AND ") {
            let max = parse_strict_i64(num_text)?;
            let col = col_part.strip_suffix(" IS NULL")?;
            if !is_plain_column(col) {
                return None;
            }
            return Some(WhereClause::LessOrEqualAndNull {
                id_col: lhs.to_string(),
                max,
                col: col.to_string(),
            });
        }
        return Some(WhereClause::LessOrEqual {
            id_col: lhs.to_string(),
            max: parse_strict_i64(rhs)?,
        });
    }
    if let Some((col, num_text)) = clause.split_once('=') {
        let target = parse_strict_i64(num_text)?;
        if is_id_column(col) {
            return Some(WhereClause::Equal {
                id_col: col.to_string(),
                target,
            });
        }
        if is_plain_column(col) {
            return Some(WhereClause::ColumnEqual(col.to_string(), target));
        }
    }
    None
}

fn parse_strict_i64(text: &str) -> Option<i64> {
    if text.is_empty() {
        return None;
    }
    let digits = text.strip_prefix('-').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn parse_content_read(command: &[u8]) -> Option<ParsedCommand> {
    let rest = command.strip_prefix(CONTENT_READ_PREFIX)?;
    let (uri_bytes, rest) = take_quoted_word(rest)?;
    let uri = std::str::from_utf8(&uri_bytes).ok()?.to_string();
    let rest = rest.strip_prefix(b" --user 0")?;
    if rest.is_empty() {
        Some(ParsedCommand::ContentRead { uri, hash: false })
    } else if rest == CONTENT_READ_SUM_SUFFIX {
        Some(ParsedCommand::ContentRead { uri, hash: true })
    } else {
        None
    }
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
        ParsedCommand::OldFind(root) => handle_find(stream, shared, &root, false),
        ParsedCommand::Find(root) => handle_find(stream, shared, &root, true),
        ParsedCommand::Checksums(paths) => handle_checksums(stream, shared, &paths),
        ParsedCommand::StatSizes(paths) => handle_stat_sizes(stream, shared, &paths),
        ParsedCommand::PmListPackages => {
            shared
                .state
                .lock()
                .expect("lock")
                .query_log
                .push(command.to_vec());
            handle_pm_list(stream, shared)
        }
        ParsedCommand::PmPath(package) => {
            shared
                .state
                .lock()
                .expect("lock")
                .query_log
                .push(command.to_vec());
            handle_pm_path(stream, shared, &package)
        }
        ParsedCommand::DumpsysPackage(package) => {
            shared
                .state
                .lock()
                .expect("lock")
                .query_log
                .push(command.to_vec());
            handle_dumpsys_package(stream, shared, &package)
        }
        ParsedCommand::ContentQuery {
            uri,
            projection,
            where_clause,
            sort,
        } => {
            shared
                .state
                .lock()
                .expect("lock")
                .query_log
                .push(command.to_vec());
            handle_content_query(
                stream,
                shared,
                &uri,
                &projection,
                where_clause.as_ref(),
                &sort,
            )
        }
        ParsedCommand::ContentRead { uri, hash } => {
            shared
                .state
                .lock()
                .expect("lock")
                .query_log
                .push(command.to_vec());
            handle_content_read(stream, shared, &uri, hash)
        }
    }
}

fn provider_refusal(uri: &str, detail: &str) -> Vec<u8> {
    format!(
        "Error while accessing provider:{uri}\njava.lang.SecurityException: {detail}\n\tat android.os.Parcel.createException(Parcel.java:1950)\n"
    )
    .into_bytes()
}

fn handle_content_query(
    stream: &mut TcpStream,
    shared: &Shared,
    uri: &str,
    projection: &[String],
    where_clause: Option<&WhereClause>,
    sort: &str,
) -> io::Result<()> {
    if sort != "_id ASC" {
        send_shell_packet(stream, 2, b"[ERROR] unsupported sort\n")?;
        send_shell_packet(stream, 3, &[0])?;
        return stream.flush();
    }

    let (cut, stdout, stderr) = {
        let mut state = shared.state.lock().expect("lock");
        let cut = state.cut_queries.contains(uri);
        if state.refused_providers.contains(uri) {
            (cut, Vec::new(), provider_refusal(uri, "Permission Denial"))
        } else if let Some(table) = state.tables.get_mut(uri) {
            let bad_where_id = match where_clause {
                Some(WhereClause::LessOrEqual { id_col, .. })
                | Some(WhereClause::Equal { id_col, .. })
                | Some(WhereClause::LessOrEqualAndNull { id_col, .. }) => {
                    // Android answers calendar/attendees from three joined tables, so an
                    // unqualified `_id` in `--where` fails as ambiguous; `Attendees._id` works.
                    if uri == CALENDAR_ATTENDEES_URI && id_col != "Attendees._id" {
                        Some(format!("ambiguous column name: {id_col}"))
                    } else if uri != CALENDAR_ATTENDEES_URI && id_col != "_id" {
                        Some(format!("Invalid column {id_col}"))
                    } else {
                        None
                    }
                }
                _ => None,
            };
            let unknown_col = projection
                .iter()
                .find(|c| c.as_str() != "_id" && !table.columns.contains(*c))
                .or_else(|| match where_clause {
                    Some(WhereClause::LessOrEqualAndNull { col, .. })
                    | Some(WhereClause::ColumnEqual(col, _))
                        if !table.columns.contains(col) =>
                    {
                        Some(col)
                    }
                    _ => None,
                });
            if let Some(reason) = bad_where_id {
                (cut, Vec::new(), provider_refusal(uri, &reason))
            } else if let Some(col) = unknown_col {
                (
                    cut,
                    Vec::new(),
                    provider_refusal(uri, &format!("Invalid column {col}")),
                )
            } else {
                let refuse_limit = table.refuse_after_rows.or_else(|| {
                    table
                        .refuse_after_queries
                        .filter(|&(after, _)| table.query_count >= after)
                        .map(|(_, rows)| rows)
                });
                // Android's MmsSmsProvider ignores projection on canonical-addresses and
                // always emits `_id, address`, even when only `_id` is requested.
                let canonical_cols = ["_id".to_string(), "address".to_string()];
                let output_cols: &[String] = if uri == CANONICAL_ADDRESSES_URI {
                    &canonical_cols
                } else {
                    projection
                };
                // Android's MmsSmsProvider ignores --sort on conversations?simple=true and
                // orders by date (newest first), so ids arrive out of order.
                let ordered_rows: Vec<(&i64, &BTreeMap<String, Value>)> =
                    if uri == CONVERSATIONS_URI {
                        table.rows.iter().rev().collect()
                    } else {
                        table.rows.iter().collect()
                    };
                let mut out = Vec::new();
                let mut matched = 0usize;
                for (&id, row) in ordered_rows {
                    let keep = match where_clause {
                        None => true,
                        Some(WhereClause::LessOrEqual { max, .. }) => id <= *max,
                        Some(WhereClause::Equal { target, .. }) => id == *target,
                        Some(WhereClause::ColumnEqual(col, target)) => {
                            matches!(row.get(col), Some(Value::Int(n)) if *n == *target)
                        }
                        Some(WhereClause::LessOrEqualAndNull { max, col, .. }) => {
                            id <= *max && matches!(row.get(col), None | Some(Value::Null))
                        }
                    };
                    if !keep {
                        continue;
                    }
                    if refuse_limit.is_some_and(|limit| matched >= limit) {
                        break;
                    }
                    out.extend_from_slice(format!("Row: {matched}").as_bytes());
                    for (col_idx, col) in output_cols.iter().enumerate() {
                        if col_idx == 0 {
                            out.push(b' ');
                        } else {
                            out.extend_from_slice(b", ");
                        }
                        out.extend_from_slice(col.as_bytes());
                        out.push(b'=');
                        if col == "_id" {
                            out.extend_from_slice(id.to_string().as_bytes());
                        } else {
                            match row.get(col) {
                                None | Some(Value::Null) => out.extend_from_slice(b"NULL"),
                                Some(Value::Int(n)) => {
                                    out.extend_from_slice(n.to_string().as_bytes())
                                }
                                Some(Value::Text(s)) => out.extend_from_slice(s.as_bytes()),
                            }
                        }
                    }
                    out.push(b'\n');
                    matched += 1;
                }
                let err = if let Some(limit) = refuse_limit {
                    if matched >= limit {
                        provider_refusal(uri, "Permission Denial")
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                };
                if out.is_empty() && err.is_empty() {
                    out.extend_from_slice(b"No result found.\n");
                }
                table.query_count += 1;
                let count = table.query_count;
                let mut due = Vec::new();
                let mut keep = Vec::new();
                for (at, change) in table.scheduled.drain(..) {
                    if at == count {
                        due.push(change);
                    } else {
                        keep.push((at, change));
                    }
                }
                table.scheduled = keep;
                for change in due {
                    match change {
                        TableChange::PutRow { columns } => insert_row(table, columns),
                        TableChange::RemoveRow { id } => {
                            table.rows.remove(&id);
                        }
                    }
                }
                if table.keep_removing {
                    if let Some((&last_id, _)) = table.rows.iter().next_back() {
                        table.rows.remove(&last_id);
                    }
                }
                (cut, out, err)
            }
        } else {
            (cut, Vec::new(), provider_refusal(uri, "Unknown URI"))
        }
    };

    if cut && !stdout.is_empty() {
        let half = stdout.len() / 2;
        send_shell_packet(stream, 1, &stdout[..half])?;
        return stream.flush();
    }
    if !stdout.is_empty() {
        send_shell_packet(stream, 1, &stdout)?;
    }
    if !stderr.is_empty() {
        send_shell_packet(stream, 2, &stderr)?;
    }
    send_shell_packet(stream, 3, &[0])?;
    stream.flush()
}

fn handle_content_read(
    stream: &mut TcpStream,
    shared: &Shared,
    uri: &str,
    hash: bool,
) -> io::Result<()> {
    let (cut, stdout, stderr) = {
        let mut state = shared.state.lock().expect("lock");
        let cut = state.cut_queries.contains(uri);
        if state.refused_providers.contains(uri) {
            let err = provider_refusal(uri, "Permission Denial");
            let out = if hash {
                let empty_sum = format!("{:x}  -\n", Sha256::digest(b""));
                empty_sum.into_bytes()
            } else {
                Vec::new()
            };
            (cut, out, err)
        } else if let Some(item) = state.items.get_mut(uri) {
            if hash {
                let sum = format!("{:x}  -\n", Sha256::digest(&item.data));
                (cut, sum.into_bytes(), Vec::new())
            } else {
                let mut data = item.data.clone();
                let corrupt = item.corrupt_once || item.corrupt_always;
                item.corrupt_once = false;
                if corrupt && !data.is_empty() {
                    data[0] ^= 0xFF;
                }
                (cut, data, Vec::new())
            }
        } else {
            (cut, Vec::new(), provider_refusal(uri, "Unknown URI"))
        }
    };

    if cut {
        let half = stdout.len() / 2;
        if half > 0 {
            send_shell_packet(stream, 1, &stdout[..half])?;
        }
        return stream.flush();
    }
    if !stdout.is_empty() {
        send_shell_packet(stream, 1, &stdout)?;
    }
    if !stderr.is_empty() {
        send_shell_packet(stream, 2, &stderr)?;
    }
    send_shell_packet(stream, 3, &[0])?;
    stream.flush()
}

struct ListingBatch {
    arg_bytes: usize,
    stdout: Vec<u8>,
}

fn path_arg_bytes(path: &[u8]) -> usize {
    path.len().saturating_add(1 + ARG_POINTER_BYTES)
}

fn group_listing_batches(records: Vec<(usize, Vec<u8>)>) -> Vec<ListingBatch> {
    let mut batches = Vec::new();
    let mut arg_bytes = 0usize;
    let mut stdout = Vec::new();
    for (cost, record) in records {
        if !stdout.is_empty() && arg_bytes.saturating_add(cost) >= FIND_BATCH_BYTES {
            batches.push(ListingBatch { arg_bytes, stdout });
            arg_bytes = 0;
            stdout = Vec::new();
        }
        arg_bytes = arg_bytes.saturating_add(cost);
        stdout.extend_from_slice(&record);
    }
    if !stdout.is_empty() {
        batches.push(ListingBatch { arg_bytes, stdout });
    }
    batches
}

fn handle_find(
    stream: &mut TcpStream,
    shared: &Shared,
    root: &[u8],
    batched: bool,
) -> io::Result<()> {
    let (cut_find, silent_find, override_status, arg_limit, batch_failure, records, exists) = {
        let state = shared.state.lock().expect("lock");
        let cut = state.cut_find_root.contains(root);
        let silent = state.silent_find_root.contains(root);
        let ov = state.find_status.get(root).cloned();
        let arg_limit = state.argument_limit;
        let bf = state.batch_failure.get(root).cloned();
        let exists = root == INTERNAL_ROOT
            || root
                .strip_prefix(b"/storage/")
                .and_then(|rest| std::str::from_utf8(rest).ok())
                .is_some_and(|name| state.sd_cards.contains(name));
        let mut prefix = root.to_vec();
        if !prefix.ends_with(b"/") {
            prefix.push(b'/');
        }
        let mut records = Vec::new();
        if exists {
            for (path, entry) in &state.files {
                if path.starts_with(&prefix) {
                    let mut line = Vec::new();
                    line.extend_from_slice(b"//");
                    line.extend_from_slice(entry.data.len().to_string().as_bytes());
                    line.push(b'/');
                    line.extend_from_slice(entry.modified.to_string().as_bytes());
                    line.push(b'/');
                    line.extend_from_slice(path);
                    line.push(b'\n');
                    records.push((path_arg_bytes(path), line));
                }
            }
        }
        (cut, silent, ov, arg_limit, bf, records, exists)
    };

    if silent_find {
        wait_bounded(shared, &shared.silent_find_release, Duration::from_secs(5));
        return Ok(());
    }
    if cut_find {
        let mut stdout = Vec::new();
        for (_, line) in &records {
            stdout.extend_from_slice(line);
        }
        let half = stdout.len() / 2;
        send_shell_packet(stream, 1, &stdout[..half])?;
        return stream.flush();
    }

    if !batched {
        let total_arg_bytes = records
            .iter()
            .fold(0usize, |sum, (cost, _)| sum.saturating_add(*cost));
        if arg_limit.is_some_and(|limit| total_arg_bytes > limit) {
            send_shell_packet(stream, 2, b"find: exec stat: Argument list too long\n")?;
            send_shell_packet(stream, 3, &[126])?;
            return stream.flush();
        }
        let mut stdout = Vec::new();
        for (_, line) in records {
            stdout.extend_from_slice(&line);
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
        return stream.flush();
    }

    let batches = group_listing_batches(records);
    let truncate = override_status
        .as_ref()
        .is_some_and(|ov| ov.truncate_stdout);
    if truncate {
        let mut stdout = Vec::new();
        for batch in batches {
            stdout.extend_from_slice(&batch.stdout);
        }
        let half = stdout.len() / 2;
        if half > 0 {
            send_shell_packet(stream, 1, &stdout[..half])?;
        }
    } else {
        let mut xargs_err: Option<Vec<u8>> = None;
        for (i, batch) in batches.iter().enumerate() {
            if let Some(bf) = batch_failure.as_ref().filter(|bf| i >= bf.after_batches) {
                xargs_err = Some(bf.stderr.clone());
                break;
            }
            if arg_limit.is_some_and(|limit| batch.arg_bytes > limit) {
                xargs_err = Some(b"xargs: exec sh: Argument list too long\n".to_vec());
                break;
            }
            send_shell_packet(stream, 1, &batch.stdout)?;
        }
        let xargs_err = xargs_err.or_else(|| batch_failure.map(|bf| bf.stderr));
        if let Some(xerr) = xargs_err {
            if !xerr.is_empty() {
                send_shell_packet(stream, 2, &xerr)?;
            }
            let (status, ferr) = match override_status {
                Some(ov) => (if ov.status > 1 { ov.status } else { 125 }, ov.stderr),
                None => (125, Vec::new()),
            };
            if !ferr.is_empty() {
                send_shell_packet(stream, 2, &ferr)?;
            }
            send_shell_packet(stream, 3, &[status])?;
            return stream.flush();
        }
    }

    let (status, stderr) = match override_status {
        Some(ov) => (ov.status, ov.stderr),
        None if exists => (0, Vec::new()),
        None => {
            let mut msg = b"find: ".to_vec();
            msg.extend_from_slice(root);
            msg.extend_from_slice(b": No such file or directory\n");
            (1, msg)
        }
    };
    if !stderr.is_empty() {
        send_shell_packet(stream, 2, &stderr)?;
    }
    send_shell_packet(stream, 3, &[status])?;
    stream.flush()
}

fn send_fault(stream: &mut TcpStream, shared: &Shared, fault: ShellFault) -> io::Result<()> {
    match fault {
        ShellFault::Reply {
            stdout,
            stderr,
            status,
        } => {
            if !stdout.is_empty() {
                send_shell_packet(stream, 1, &stdout)?;
            }
            if !stderr.is_empty() {
                send_shell_packet(stream, 2, &stderr)?;
            }
            send_shell_packet(stream, 3, &[status])?;
            stream.flush()
        }
        ShellFault::Cut { stdout } => {
            if !stdout.is_empty() {
                send_shell_packet(stream, 1, &stdout)?;
            }
            stream.flush()
        }
        ShellFault::Stdout(stdout) => {
            if !stdout.is_empty() {
                send_shell_packet(stream, 1, &stdout)?;
            }
            send_shell_packet(stream, 3, &[0])?;
            stream.flush()
        }
        ShellFault::Silent => {
            let release = AtomicBool::new(false);
            wait_bounded(shared, &release, Duration::from_secs(5));
            Ok(())
        }
    }
}

fn handle_pm_list(stream: &mut TcpStream, shared: &Shared) -> io::Result<()> {
    let (fault, stdout) = {
        let state = shared.state.lock().expect("lock");
        if let Some(fault) = state.pm_list_fault.clone() {
            (Some(fault), Vec::new())
        } else {
            let mut out = Vec::new();
            for package in state.apps.keys() {
                out.extend_from_slice(b"package:");
                out.extend_from_slice(package.as_bytes());
                out.push(b'\n');
            }
            for extra in &state.pm_list_extra_lines {
                out.extend_from_slice(extra.as_bytes());
                out.push(b'\n');
            }
            (None, out)
        }
    };
    if let Some(fault) = fault {
        return send_fault(stream, shared, fault);
    }
    if !stdout.is_empty() {
        send_shell_packet(stream, 1, &stdout)?;
    }
    send_shell_packet(stream, 3, &[0])?;
    stream.flush()
}

fn handle_pm_path(stream: &mut TcpStream, shared: &Shared, package: &str) -> io::Result<()> {
    let (fault, stop_after, stdout, status) = {
        let mut state = shared.state.lock().expect("lock");
        let stop_after = state.stop_after_pm_path.remove(package);
        if let Some(fault) = state.pm_path_fault.get(package).cloned() {
            (Some(fault), stop_after, Vec::new(), 0)
        } else if let Some(app) = state.apps.get(package) {
            let mut out = Vec::new();
            for path in &app.apks {
                out.extend_from_slice(b"package:");
                out.extend_from_slice(path.as_bytes());
                out.push(b'\n');
            }
            if let Some(extras) = state.pm_path_extra_lines.get(package) {
                for extra in extras {
                    out.extend_from_slice(extra.as_bytes());
                    out.push(b'\n');
                }
            }
            (None, stop_after, out, 0)
        } else {
            (None, stop_after, Vec::new(), 1)
        }
    };
    if let Some(flag) = stop_after {
        flag.store(true, Ordering::SeqCst);
    }
    if let Some(fault) = fault {
        return send_fault(stream, shared, fault);
    }
    if !stdout.is_empty() {
        send_shell_packet(stream, 1, &stdout)?;
    }
    send_shell_packet(stream, 3, &[status])?;
    stream.flush()
}

fn handle_dumpsys_package(
    stream: &mut TcpStream,
    shared: &Shared,
    package: &str,
) -> io::Result<()> {
    let (fault, stdout) = {
        let state = shared.state.lock().expect("lock");
        if let Some(fault) = state.dumpsys_fault.get(package).cloned() {
            (Some(fault), Vec::new())
        } else if let Some(app) = state.apps.get(package) {
            let mut text = format!("Packages:\n  Package [{package}] (1234abcd):\n");
            if let Some(vc) = app.version_code {
                text.push_str(&format!("    versionCode={vc} minSdk=26 targetSdk=34\n"));
            }
            if let Some(vn) = &app.version_name {
                text.push_str(&format!("    versionName={vn}\n"));
            }
            (None, text.into_bytes())
        } else {
            (
                None,
                format!("Unable to find package: {package}\n").into_bytes(),
            )
        }
    };
    if let Some(fault) = fault {
        return send_fault(stream, shared, fault);
    }
    if !stdout.is_empty() {
        send_shell_packet(stream, 1, &stdout)?;
    }
    send_shell_packet(stream, 3, &[0])?;
    stream.flush()
}

fn handle_stat_sizes(stream: &mut TcpStream, shared: &Shared, paths: &[Vec<u8>]) -> io::Result<()> {
    let (fault, stdout) = {
        let state = shared.state.lock().expect("lock");
        let fault = paths.iter().find_map(|p| state.stat_fault.get(p).cloned());
        if let Some(fault) = fault {
            (Some(fault), Vec::new())
        } else {
            let mut out = Vec::new();
            for path in paths {
                match state.files.get(path) {
                    Some(entry) => {
                        out.extend_from_slice(entry.data.len().to_string().as_bytes());
                        out.push(b'\n');
                    }
                    None => out.extend_from_slice(b"unreadable\n"),
                }
            }
            (None, out)
        }
    };
    if let Some(fault) = fault {
        return send_fault(stream, shared, fault);
    }
    if !stdout.is_empty() {
        send_shell_packet(stream, 1, &stdout)?;
    }
    send_shell_packet(stream, 3, &[0])?;
    stream.flush()
}

fn handle_checksums(stream: &mut TcpStream, shared: &Shared, paths: &[Vec<u8>]) -> io::Result<()> {
    let (fault, checksum_delay, stop_after_checksum, stdout) = {
        let mut state = shared.state.lock().expect("lock");
        let fault = paths
            .iter()
            .find_map(|p| state.checksum_fault.get(p).cloned());
        if let Some(fault) = fault {
            (Some(fault), None, None, Vec::new())
        } else {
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
            (None, delay, stop_after, out)
        }
    };
    if let Some(fault) = fault {
        return send_fault(stream, shared, fault);
    }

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
        assert!(parse_command(
            b"content query --uri 'content://sms' --user 0 --projection '_id' --sort '_id ASC'"
        )
        .is_ok());
        assert!(parse_command(
            b"content query --uri 'content://sms' --user 0 --projection '_id' --where '_id<=5 AND body IS NULL' --sort '_id ASC'"
        )
        .is_ok());
        assert!(parse_command(
            b"content query --uri 'content://sms' --projection '_id' --sort '_id ASC'"
        )
        .is_err());
        assert!(parse_command(
            b"content query --uri 'content://sms' --user 0 --sort '_id ASC' --projection '_id'"
        )
        .is_err());
        assert!(parse_command(
            b"content query --uri 'content://sms' --user 0 --projection '_id' --where '_id>5' --sort '_id ASC'"
        )
        .is_err());
        assert!(parse_command(
            b"content query --uri 'content://mms/1/addr' --user 0 --projection '_id:address' --where 'type=137' --sort '_id ASC'"
        )
        .is_ok());
        assert!(parse_command(
            b"content query --uri 'content://mms/1/addr' --user 0 --projection '_id:address' --where 'bad-col=137' --sort '_id ASC'"
        )
        .is_err());
        assert!(parse_command(
            b"content query --uri 'content://mms/1/addr' --user 0 --projection '_id:address' --where 'type=abc' --sort '_id ASC'"
        )
        .is_err());
        assert!(parse_command(b"content read --uri 'content://mms/part/1' --user 0").is_ok());
        assert!(
            parse_command(b"content read --uri 'content://mms/part/1' --user 0 | sha256sum")
                .is_ok()
        );
        assert!(parse_command(b"content read --uri 'content://mms/part/1'").is_err());
        assert!(parse_command(b"content read --uri 'content://mms/part/1' | sha256sum").is_err());
        assert!(
            parse_command(b"content read --uri 'content://mms/part/1' --user 0 | md5sum").is_err()
        );
        assert!(matches!(
            parse_command(b"pm list packages -3 --user 0"),
            Ok(ParsedCommand::PmListPackages)
        ));
        assert!(parse_command(b"pm list packages -3").is_err());
        assert!(parse_command(b"pm list packages --user 0").is_err());
        assert!(matches!(
            parse_command(b"pm path --user 0 'com.example.app'"),
            Ok(ParsedCommand::PmPath(pkg)) if pkg == "com.example.app"
        ));
        assert!(parse_command(b"pm path 'com.example.app'").is_err());
        assert!(parse_command(b"pm path --user 0 com.example.app").is_err());
        assert!(matches!(
            parse_command(b"dumpsys package 'com.example.app'"),
            Ok(ParsedCommand::DumpsysPackage(pkg)) if pkg == "com.example.app"
        ));
        assert!(parse_command(b"dumpsys package com.example.app").is_err());
        assert!(matches!(
            parse_command(b"for f in '/data/app/a/base.apk'; do stat -c '%s' \"$f\" || echo unreadable; done"),
            Ok(ParsedCommand::StatSizes(paths)) if paths == vec![b"/data/app/a/base.apk".to_vec()]
        ));
        assert!(
            parse_command(b"for f in '/a'; do stat -c '%Y' \"$f\" || echo unreadable; done")
                .is_err()
        );
    }

    fn run_shell_output(phone: &FakePhone, command: &str) -> (String, String) {
        let mut stream = TcpStream::connect(phone.addr()).unwrap();
        let req = format!("host:transport:{}", phone.serial());
        write_hex_block(&mut stream, req.as_bytes()).unwrap();
        let mut okay = [0u8; 4];
        stream.read_exact(&mut okay).unwrap();
        assert_eq!(&okay, b"OKAY");

        let svc = format!("shell,v2,raw:{command}");
        write_hex_block(&mut stream, svc.as_bytes()).unwrap();
        stream.read_exact(&mut okay).unwrap();
        assert_eq!(&okay, b"OKAY");

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        loop {
            let mut id = [0u8; 1];
            stream.read_exact(&mut id).unwrap();
            let mut len_buf = [0u8; 4];
            stream.read_exact(&mut len_buf).unwrap();
            let len = u32::from_le_bytes(len_buf) as usize;
            let mut data = vec![0u8; len];
            stream.read_exact(&mut data).unwrap();
            match id[0] {
                1 => stdout.extend_from_slice(&data),
                2 => stderr.extend_from_slice(&data),
                3 => break,
                _ => {}
            }
        }
        (
            String::from_utf8(stdout).unwrap(),
            String::from_utf8(stderr).unwrap(),
        )
    }

    fn run_shell_stdout(phone: &FakePhone, command: &str) -> String {
        run_shell_output(phone, command).0
    }

    #[test]
    fn canonical_addresses_ignores_projection_and_returns_id_and_address() {
        let phone = FakePhone::start();
        phone.put_row(
            CANONICAL_ADDRESSES_URI,
            &[
                ("_id", Value::Int(1)),
                ("address", Value::Text("+10000000001".into())),
            ],
        );
        let out = run_shell_stdout(
            &phone,
            "content query --uri 'content://mms-sms/canonical-addresses' --user 0 --projection '_id' --sort '_id ASC'",
        );
        assert_eq!(out, "Row: 0 _id=1, address=+10000000001\n");
    }

    #[test]
    fn parses_new_and_old_find_commands_and_rejects_changes() {
        let wrap = |quoted: &[u8]| {
            let mut cmd = FIND_PREFIX.to_vec();
            cmd.extend_from_slice(quoted);
            cmd.extend_from_slice(FIND_SUFFIX);
            cmd
        };
        assert!(matches!(
            parse_command(&wrap(b"'/storage/emulated/0'")),
            Ok(ParsedCommand::Find(root)) if root == b"/storage/emulated/0"
        ));
        assert!(matches!(
            parse_command(&wrap(b"'/storage/it'\\''s'")),
            Ok(ParsedCommand::Find(root)) if root == b"/storage/it's"
        ));
        assert!(matches!(
            parse_command(b"find '/storage/emulated/0' -type f -exec stat -c '//%s/%Y/%n' {} +"),
            Ok(ParsedCommand::OldFind(root)) if root == b"/storage/emulated/0"
        ));

        let good = String::from_utf8(wrap(b"'/storage/emulated/0'")).unwrap();
        let mutated = [
            good.replace("-0 -r -s 65536", "-r -s 65536"),
            good.replace("-0 -r -s 65536", "-0 -s 65536"),
            good.replace("-s 65536", "-s 32768"),
            good.replace("echo $? >&3; ", ""),
            good.replace("exit 255", "exit 1"),
            good.replace("[ $? -le 1 ]", "[ $? -le 0 ]"),
            good.replace(" >&4", ""),
            good.replace(" 3>&1", ""),
            good.replace(" 4>&1", ""),
            good.replace("exit 125", "exit 1"),
            good.replace("${s:-255}", "${s:-0}"),
            format!(" {good}"),
            format!("{good} "),
        ];
        for bad in mutated {
            assert!(parse_command(bad.as_bytes()).is_err(), "accepted: {bad}");
        }
        assert!(parse_command(&wrap(b"/storage/emulated/0")).is_err());
        assert!(parse_command(&wrap(b"'/a' '/b'")).is_err());
    }

    #[test]
    fn conversations_simple_ignores_sort_and_returns_descending_ids() {
        let phone = FakePhone::start();
        phone.put_row(
            CONVERSATIONS_URI,
            &[
                ("_id", Value::Int(2)),
                ("recipient_ids", Value::Text("1".into())),
            ],
        );
        phone.put_row(
            CONVERSATIONS_URI,
            &[
                ("_id", Value::Int(9)),
                ("recipient_ids", Value::Text("2".into())),
            ],
        );
        let out = run_shell_stdout(
            &phone,
            "content query --uri 'content://mms-sms/conversations?simple=true' --user 0 --projection '_id:recipient_ids' --sort '_id ASC'",
        );
        assert_eq!(
            out,
            "Row: 0 _id=9, recipient_ids=2\nRow: 1 _id=2, recipient_ids=1\n"
        );
    }

    #[test]
    fn calendar_attendees_refuses_plain_id_and_accepts_qualified_id() {
        let phone = FakePhone::start();
        phone.put_row(
            CALENDAR_ATTENDEES_URI,
            &[
                ("_id", Value::Int(1)),
                ("attendeeName", Value::Text("Ada".into())),
            ],
        );
        phone.put_row(
            CALENDAR_ATTENDEES_URI,
            &[("_id", Value::Int(2)), ("attendeeName", Value::Null)],
        );

        let (bad_out, bad_err) = run_shell_output(
            &phone,
            "content query --uri 'content://com.android.calendar/attendees' --user 0 --projection '_id:attendeeName' --where '_id<=2' --sort '_id ASC'",
        );
        assert!(bad_out.is_empty());
        assert!(bad_err.contains("ambiguous column name: _id"));

        let (bad_single_out, bad_single_err) = run_shell_output(
            &phone,
            "content query --uri 'content://com.android.calendar/attendees' --user 0 --projection '_id:attendeeName' --where '_id=1' --sort '_id ASC'",
        );
        assert!(bad_single_out.is_empty());
        assert!(bad_single_err.contains("ambiguous column name: _id"));

        let (range_out, range_err) = run_shell_output(
            &phone,
            "content query --uri 'content://com.android.calendar/attendees' --user 0 --projection '_id:attendeeName' --where 'Attendees._id<=2' --sort '_id ASC'",
        );
        assert!(range_err.is_empty());
        assert_eq!(
            range_out,
            "Row: 0 _id=1, attendeeName=Ada\nRow: 1 _id=2, attendeeName=NULL\n"
        );

        let (single_out, single_err) = run_shell_output(
            &phone,
            "content query --uri 'content://com.android.calendar/attendees' --user 0 --projection '_id:attendeeName' --where 'Attendees._id=1' --sort '_id ASC'",
        );
        assert!(single_err.is_empty());
        assert_eq!(single_out, "Row: 0 _id=1, attendeeName=Ada\n");

        let (null_out, null_err) = run_shell_output(
            &phone,
            "content query --uri 'content://com.android.calendar/attendees' --user 0 --projection '_id' --where 'Attendees._id<=2 AND attendeeName IS NULL' --sort '_id ASC'",
        );
        assert!(null_err.is_empty());
        assert_eq!(null_out, "Row: 0 _id=2\n");
    }

    #[test]
    fn pm_list_pm_path_and_dumpsys_answer_and_apply_faults() {
        let phone = FakePhone::start();
        assert_eq!(run_shell_stdout(&phone, "pm list packages -3 --user 0"), "");

        phone.put_app(
            "com.example.one",
            Some(12),
            Some("1.2"),
            &[
                ("/data/app/one/base.apk", b"base"),
                ("/data/app/one/split_en.apk", b"split"),
            ],
        );
        assert_eq!(
            run_shell_stdout(&phone, "pm list packages -3 --user 0"),
            "package:com.example.one\n"
        );
        assert_eq!(
            run_shell_stdout(&phone, "pm path --user 0 'com.example.one'"),
            "package:/data/app/one/base.apk\npackage:/data/app/one/split_en.apk\n"
        );
        let dumpsys = run_shell_stdout(&phone, "dumpsys package 'com.example.one'");
        assert!(dumpsys.contains("Package [com.example.one]"));
        assert!(dumpsys.contains("versionCode=12 "));
        assert!(dumpsys.contains("versionName=1.2\n"));
        assert_eq!(
            run_shell_stdout(
                &phone,
                "for f in '/data/app/one/base.apk' '/data/app/one/split_en.apk'; do stat -c '%s' \"$f\" || echo unreadable; done"
            ),
            "4\n5\n"
        );

        phone.set_pm_list_extra_lines(vec!["package:badpkg".into()]);
        assert_eq!(
            run_shell_stdout(&phone, "pm list packages -3 --user 0"),
            "package:com.example.one\npackage:badpkg\n"
        );
        phone.set_pm_list_fault(Some(ShellFault::Reply {
            stdout: Vec::new(),
            stderr: b"SecurityException: denied\n".to_vec(),
            status: 1,
        }));
        let (out, err) = run_shell_output(&phone, "pm list packages -3 --user 0");
        assert!(out.is_empty());
        assert!(err.contains("SecurityException"));
    }
}
