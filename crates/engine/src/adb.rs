//! A small client for the adb server that Google's platform-tools run on this computer.
//!
//! Talking to the server directly lets one connection copy many files, instead of
//! starting an `adb pull` process for each one.

use std::ffi::OsStr;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_CHUNK: usize = 64 * 1024;
/// How long a stoppable read waits before checking the stop flag again.
const STOP_SLICE: Duration = Duration::from_millis(200);
/// How long `adb start-server` may take before it is ended.
const START_SERVER_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum bytes kept from a child process's stdout or stderr; the rest is still drained.
const MAX_ADB_OUTPUT: usize = 64 * 1024;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// How long a sync connection may stay silent before it is treated as lost.
const DEFAULT_QUIET_LIMIT: Duration = Duration::from_secs(60);
/// How long a listing or other shell command may stay silent before it is treated as lost.
const DEFAULT_COMMAND_QUIET_LIMIT: Duration = Duration::from_secs(5 * 60);
/// Conservative read speed assumed when sizing checksum silence limits (bytes per second).
const DEFAULT_CHECKSUM_SPEED: u64 = 4 * 1024 * 1024;
/// The longest shell command we send. The protocol allows 65,535 bytes.
pub const MAX_COMMAND: usize = 30_000;
/// Android's adb daemon refuses any sync path longer than this.
pub const MAX_PATH: usize = 1024;
/// Default local port used by the adb server.
pub const DEFAULT_PORT: u16 = 5037;

/// Parses the adb server port from an optional environment value, falling back to 5037.
pub fn server_addr_from_env(port_env: Option<&str>) -> SocketAddr {
    let port = port_env
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|&p| p > 0)
        .unwrap_or(DEFAULT_PORT);
    SocketAddr::from(([127, 0, 0, 1], port))
}

/// Returns the local adb server address (`127.0.0.1:5037`, or `ANDROID_ADB_SERVER_PORT`).
pub fn default_server_addr() -> SocketAddr {
    let env = std::env::var("ANDROID_ADB_SERVER_PORT").ok();
    server_addr_from_env(env.as_deref())
}

#[derive(Debug)]
pub enum Error {
    /// The phone or the adb server went away. Nothing more can be copied on this connection.
    Lost(io::Error),
    /// The phone or the adb server answered, and the answer was no.
    Refused(String),
    /// Writing on this computer failed.
    Local(io::Error),
    /// The caller asked to stop.
    Stopped,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Lost(e) => write!(f, "lost the connection to the phone ({e})"),
            Error::Refused(m) => write!(f, "{m}"),
            Error::Local(e) => write!(f, "could not write on this computer ({e})"),
            Error::Stopped => write!(f, "stopped"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        let e = match e.kind() {
            // Windows/Linux report TimedOut and macOS reports WouldBlock for socket timeouts.
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => {
                io::Error::new(io::ErrorKind::TimedOut, "the phone stopped responding")
            }
            _ => e,
        };
        Error::Lost(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

fn protocol_error(what: &str) -> Error {
    Error::Lost(io::Error::new(io::ErrorKind::InvalidData, what.to_string()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub serial: String,
    pub state: String,
    pub model: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Server {
    addr: SocketAddr,
    quiet_limit: Duration,
    command_quiet_limit: Duration,
    checksum_speed: u64,
    stop: Option<Arc<AtomicBool>>,
}

pub struct ShellOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub status: u8,
}

impl Server {
    pub fn new(addr: SocketAddr) -> Self {
        Server {
            addr,
            quiet_limit: DEFAULT_QUIET_LIMIT,
            command_quiet_limit: DEFAULT_COMMAND_QUIET_LIMIT,
            checksum_speed: DEFAULT_CHECKSUM_SPEED,
            stop: None,
        }
    }

    /// Sets a shared flag that stops scans and copies promptly when turned on.
    pub fn with_stop(mut self, stop: Arc<AtomicBool>) -> Self {
        self.stop = Some(stop);
        self
    }

    pub fn is_stopped(&self) -> bool {
        self.stop
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
    }

    pub fn check_stopped(&self) -> Result<()> {
        if self.is_stopped() {
            Err(Error::Stopped)
        } else {
            Ok(())
        }
    }

    /// Sets how long a sync connection may stay silent before it is treated as lost.
    pub fn with_quiet_limit(mut self, limit: Duration) -> Self {
        self.quiet_limit = limit;
        self
    }

    /// Sets how long a shell command may stay silent before it is treated as lost.
    pub fn with_command_quiet_limit(mut self, limit: Duration) -> Self {
        self.command_quiet_limit = limit;
        self
    }

    /// Sets the assumed checksum read speed in bytes per second. Zero is treated as 1.
    pub fn with_checksum_speed(mut self, bytes_per_second: u64) -> Self {
        self.checksum_speed = bytes_per_second.max(1);
        self
    }

    pub fn command_quiet_limit(&self) -> Duration {
        self.command_quiet_limit
    }

    /// Silence limit for a checksum command whose largest file has `largest` bytes.
    pub fn checksum_quiet_limit(&self, largest: u64) -> Duration {
        self.command_quiet_limit
            .saturating_add(Duration::from_secs(largest / self.checksum_speed))
    }

    fn connect(&self) -> Result<StopStream> {
        self.check_stopped()?;
        let stream = TcpStream::connect_timeout(&self.addr, Duration::from_secs(5))?;
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(self.quiet_limit))?;
        StopStream::new(stream, self.stop.clone(), self.quiet_limit)
    }

    pub fn is_running(&self) -> bool {
        self.connect().is_ok()
    }

    pub fn devices(&self) -> Result<Vec<Device>> {
        let mut stream = self.connect()?;
        request(&mut stream, b"host:devices-l")?;
        let list = read_hex_block(&mut stream)?;
        stream.check_stopped()?;
        Ok(parse_devices(&String::from_utf8_lossy(&list)))
    }

    fn open(&self, serial: &str, service: &[u8]) -> Result<StopStream> {
        let mut stream = self.connect()?;
        request(&mut stream, format!("host:transport:{serial}").as_bytes())
            .map_err(lost_if_refused)?;
        request(&mut stream, service).map_err(lost_if_refused)?;
        Ok(stream)
    }

    /// Runs a command on the phone. A connection that ends before the phone reports an
    /// exit status is an error, so a cut-off listing can never look like a complete one.
    pub fn shell(
        &self,
        serial: &str,
        command: &[u8],
        quiet_limit: Duration,
    ) -> Result<ShellOutput> {
        self.check_stopped()?;
        let mut service = b"shell,v2,raw:".to_vec();
        service.extend_from_slice(command);
        // Check before open(), which maps refusals to Lost.
        if service.len() > 0xffff {
            return Err(Error::Refused(
                "the request to the phone was too long".into(),
            ));
        }
        let mut stream = self.open(serial, &service)?;
        stream.set_quiet_limit(quiet_limit)?;
        let mut out = ShellOutput {
            stdout: Vec::new(),
            stderr: Vec::new(),
            status: 0,
        };
        loop {
            let mut head = [0u8; 5];
            stream.read_exact(&mut head)?;
            let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]);
            match head[0] {
                1 => stream.read_to_end(u64::from(len), &mut out.stdout)?,
                2 => stream.read_to_end(u64::from(len), &mut out.stderr)?,
                3 => {
                    let mut status = [0u8; 1];
                    stream.read_exact(&mut status)?;
                    stream.check_stopped()?;
                    out.status = status[0];
                    return Ok(out);
                }
                _ => stream.discard(u64::from(len))?,
            }
        }
    }

    pub fn sync(&self, serial: &str) -> Result<Sync> {
        Ok(Sync {
            stream: self.open(serial, b"sync:")?,
        })
    }
}

/// Wraps a TCP stream so reads wait in short slices and return `Error::Stopped` promptly.
struct StopStream {
    stream: TcpStream,
    stop: Option<Arc<AtomicBool>>,
    quiet_limit: Duration,
    current_timeout: Duration,
}

impl StopStream {
    fn new(
        stream: TcpStream,
        stop: Option<Arc<AtomicBool>>,
        quiet_limit: Duration,
    ) -> Result<Self> {
        let current_timeout = match &stop {
            Some(_) => quiet_limit.min(STOP_SLICE).max(Duration::from_millis(1)),
            None => quiet_limit,
        };
        stream.set_read_timeout(Some(current_timeout))?;
        Ok(StopStream {
            stream,
            stop,
            quiet_limit,
            current_timeout,
        })
    }

    fn is_stopped(&self) -> bool {
        self.stop
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
    }

    fn check_stopped(&self) -> Result<()> {
        if self.is_stopped() {
            Err(Error::Stopped)
        } else {
            Ok(())
        }
    }

    fn set_quiet_limit(&mut self, limit: Duration) -> Result<()> {
        self.quiet_limit = limit;
        let next = match &self.stop {
            Some(_) => limit.min(STOP_SLICE).max(Duration::from_millis(1)),
            None => limit,
        };
        if next != self.current_timeout {
            self.stream.set_read_timeout(Some(next))?;
            self.current_timeout = next;
        }
        Ok(())
    }

    fn write_all(&mut self, data: &[u8]) -> Result<()> {
        self.check_stopped()?;
        self.stream.write_all(data)?;
        Ok(())
    }

    fn read_exact(&mut self, buf: &mut [u8]) -> Result<()> {
        let mut done = 0;
        while done < buf.len() {
            let n = self.read_some(&mut buf[done..])?;
            if n == 0 {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
            }
            done += n;
        }
        Ok(())
    }

    fn read_to_end(&mut self, max: u64, out: &mut Vec<u8>) -> Result<()> {
        let mut left = max;
        let mut chunk = [0u8; 8192];
        while left > 0 {
            let want = usize::try_from(left)
                .unwrap_or(chunk.len())
                .min(chunk.len());
            let n = self.read_some(&mut chunk[..want])?;
            if n == 0 {
                return Err(protocol_error("the phone stopped in the middle of a reply"));
            }
            out.extend_from_slice(&chunk[..n]);
            left -= n as u64;
        }
        Ok(())
    }

    fn discard(&mut self, max: u64) -> Result<()> {
        let mut left = max;
        let mut chunk = [0u8; 8192];
        while left > 0 {
            let want = usize::try_from(left)
                .unwrap_or(chunk.len())
                .min(chunk.len());
            let n = self.read_some(&mut chunk[..want])?;
            if n == 0 {
                return Err(protocol_error("the phone stopped in the middle of a reply"));
            }
            left -= n as u64;
        }
        Ok(())
    }

    fn read_some(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.check_stopped()?;
        if self.stop.is_none() {
            loop {
                match self.stream.read(buf) {
                    Ok(n) => return Ok(n),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e.into()),
                }
            }
        }
        let started = Instant::now();
        loop {
            self.check_stopped()?;
            let elapsed = started.elapsed();
            if elapsed >= self.quiet_limit {
                return Err(Error::from(io::Error::from(io::ErrorKind::TimedOut)));
            }
            let remaining = self.quiet_limit - elapsed;
            // Keep timeout at least 1 ms because 0 disables SO_RCVTIMEO on Unix.
            let slice = remaining.min(STOP_SLICE).max(Duration::from_millis(1));
            if slice != self.current_timeout {
                self.stream.set_read_timeout(Some(slice))?;
                self.current_timeout = slice;
            }
            match self.stream.read(buf) {
                Ok(n) => return Ok(n),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
}

/// A connection that copies files, one after another.
pub struct Sync {
    stream: StopStream,
}

impl Sync {
    /// Sends the contents of one phone file to `sink`, piece by piece.
    /// After any error, drop this connection and open a new one.
    pub fn receive(
        &mut self,
        path: &[u8],
        mut sink: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> Result<()> {
        self.stream.check_stopped()?;
        if path.len() > MAX_PATH {
            return Err(Error::Refused(format!(
                "its path is too long for adb to send ({} bytes, the limit is {MAX_PATH})",
                path.len()
            )));
        }
        let mut message = b"RECV".to_vec();
        message.extend_from_slice(&(path.len() as u32).to_le_bytes());
        message.extend_from_slice(path);
        self.stream.write_all(&message)?;
        let mut buffer = vec![0u8; MAX_CHUNK];
        loop {
            let mut head = [0u8; 8];
            self.stream.read_exact(&mut head)?;
            let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
            match &head[..4] {
                b"DONE" => return Ok(()),
                b"DATA" | b"FAIL" if len > MAX_CHUNK => {
                    return Err(protocol_error("the phone sent an oversized piece"));
                }
                b"DATA" => {
                    self.stream.read_exact(&mut buffer[..len])?;
                    self.stream.check_stopped()?;
                    sink(&buffer[..len]).map_err(Error::Local)?;
                }
                b"FAIL" => {
                    self.stream.read_exact(&mut buffer[..len])?;
                    self.stream.check_stopped()?;
                    return Err(Error::Refused(
                        String::from_utf8_lossy(&buffer[..len]).into_owned(),
                    ));
                }
                _ => return Err(protocol_error("the phone sent an unknown reply")),
            }
        }
    }
}

fn lost_if_refused(error: Error) -> Error {
    match error {
        Error::Refused(reason) => Error::Lost(io::Error::new(io::ErrorKind::NotConnected, reason)),
        other => other,
    }
}

fn request(stream: &mut StopStream, service: &[u8]) -> Result<()> {
    stream.check_stopped()?;
    if service.len() > 0xffff {
        return Err(Error::Refused(
            "the request to the phone was too long".into(),
        ));
    }
    let mut message = format!("{:04x}", service.len()).into_bytes();
    message.extend_from_slice(service);
    stream.write_all(&message)?;
    let mut status = [0u8; 4];
    stream.read_exact(&mut status)?;
    match &status {
        b"OKAY" => Ok(()),
        b"FAIL" => {
            let reason = read_hex_block(stream)?;
            stream.check_stopped()?;
            Err(Error::Refused(
                String::from_utf8_lossy(&reason).into_owned(),
            ))
        }
        _ => Err(protocol_error(
            "port 5037 is answered by something other than adb",
        )),
    }
}

fn read_hex_block(stream: &mut StopStream) -> Result<Vec<u8>> {
    let mut size = [0u8; 4];
    stream.read_exact(&mut size)?;
    let len = std::str::from_utf8(&size)
        .ok()
        .and_then(|s| usize::from_str_radix(s, 16).ok())
        .ok_or_else(|| protocol_error("adb sent a bad length"))?;
    let mut block = vec![0u8; len];
    stream.read_exact(&mut block)?;
    Ok(block)
}

fn parse_devices(list: &str) -> Vec<Device> {
    list.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let serial = words.next()?.to_string();
            let state = words.next()?.to_string();
            let model = words
                .find_map(|w| w.strip_prefix("model:"))
                .map(|m| m.replace('_', " "));
            Some(Device {
                serial,
                state,
                model,
            })
        })
        .collect()
}

/// Quotes a path so the phone's shell reads it as one plain word.
pub fn quote(path: &[u8]) -> Vec<u8> {
    let mut quoted = vec![b'\''];
    for &b in path {
        if b == b'\'' {
            quoted.extend_from_slice(b"'\\''");
        } else {
            quoted.push(b);
        }
    }
    quoted.push(b'\'');
    quoted
}

pub(crate) fn adb_name() -> &'static str {
    if cfg!(windows) {
        "adb.exe"
    } else {
        "adb"
    }
}

/// Builds the ordered list of candidate adb paths from explicit inputs so callers do not
/// have to mutate environment variables in tests. Relative and empty PATH entries are skipped.
pub(crate) fn adb_candidates(
    exe_dir: Option<&Path>,
    local_app_data: Option<&Path>,
    home: Option<&Path>,
    data_dir: Option<&Path>,
    path_env: Option<&OsStr>,
) -> Vec<PathBuf> {
    let name = adb_name();
    let mut places = Vec::new();
    if let Some(folder) = exe_dir {
        places.push(folder.join(name));
        places.push(folder.join("platform-tools").join(name));
    }
    if let Some(local) = local_app_data {
        places.push(local.join("Android/Sdk/platform-tools").join(name));
    }
    if let Some(home) = home {
        places.push(home.join("Library/Android/sdk/platform-tools").join(name));
    }
    if let Some(data) = data_dir {
        places.push(data.join("platform-tools").join(name));
    }
    if let Some(path_env) = path_env {
        for dir in std::env::split_paths(path_env) {
            if !dir.as_os_str().is_empty() && dir.is_absolute() {
                places.push(dir.join(name));
            }
        }
    }
    places
}

/// Looks for adb beside this program, then in Android Studio's usual folders, then on the PATH.
pub fn find_adb() -> PathBuf {
    let exe = std::env::current_exe().ok();
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    adb_candidates(
        exe.as_deref().and_then(Path::parent),
        local.as_deref(),
        home.as_deref(),
        None,
        None,
    )
    .into_iter()
    .find(|p| p.is_file())
    .unwrap_or_else(|| PathBuf::from(adb_name()))
}

pub(crate) struct AdbOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Builds a command for running adb with no stdin handle and no Windows console window.
pub(crate) fn adb_command(adb: &Path) -> Command {
    let mut cmd = Command::new(adb);
    cmd.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Runs adb with a wall-clock timeout, draining stdout and stderr on background threads so the
/// child can never block on a full pipe and a daemon inheriting the pipes cannot hang the caller.
pub(crate) fn run_adb(
    adb: &Path,
    args: &[&str],
    timeout: Duration,
    wait_for_stdout: bool,
) -> io::Result<AdbOutput> {
    let mut child = adb_command(adb)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let (stdout_buf, stdout_eof) = match child.stdout.take() {
        Some(pipe) => drain_pipe(pipe, MAX_ADB_OUTPUT),
        None => (Arc::new(Mutex::new(Vec::new())), closed_receiver()),
    };
    let (stderr_buf, stderr_eof) = match child.stderr.take() {
        Some(pipe) => drain_pipe(pipe, MAX_ADB_OUTPUT),
        None => (Arc::new(Mutex::new(Vec::new())), closed_receiver()),
    };
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "the phone connection tool stopped responding",
                    ));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        }
    };
    // Give the reader thread a brief moment for final bytes without waiting on inherited pipes.
    if wait_for_stdout {
        let _ = stdout_eof.recv_timeout(Duration::from_millis(200));
    }
    if !status.success() {
        let _ = stderr_eof.recv_timeout(Duration::from_millis(100));
    }
    let stdout = stdout_buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let stderr = stderr_buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Ok(AdbOutput {
        status,
        stdout,
        stderr,
    })
}

fn closed_receiver() -> mpsc::Receiver<()> {
    let (_tx, rx) = mpsc::channel();
    rx
}

fn drain_pipe(
    mut pipe: impl Read + Send + 'static,
    max_bytes: usize,
) -> (Arc<Mutex<Vec<u8>>>, mpsc::Receiver<()>) {
    let saved = Arc::new(Mutex::new(Vec::new()));
    let saved_bg = Arc::clone(&saved);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match pipe.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let mut out = saved_bg.lock().unwrap_or_else(|e| e.into_inner());
                    let room = max_bytes.saturating_sub(out.len());
                    if room > 0 {
                        out.extend_from_slice(&buf[..n.min(room)]);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = tx.send(());
    });
    (saved, rx)
}

pub fn start_server(adb: &Path) -> io::Result<()> {
    let output = run_adb(adb, &["start-server"], START_SERVER_TIMEOUT, false)?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_device_list() {
        let list = "R5CT\tdevice usb:1-1 product:a model:Pixel_8 device:b transport_id:1\nABC unauthorized usb:1-2\n";
        let devices = parse_devices(list);
        assert_eq!(devices[0].model.as_deref(), Some("Pixel 8"));
        assert_eq!(
            devices[1],
            Device {
                serial: "ABC".into(),
                state: "unauthorized".into(),
                model: None
            }
        );
    }

    #[test]
    fn quotes_awkward_paths() {
        assert_eq!(quote(b"it's $HOME"), b"'it'\\''s $HOME'");
    }

    #[test]
    fn checksum_quiet_limit_scales_with_file_size() {
        let server = Server::new("127.0.0.1:1".parse().unwrap());
        assert_eq!(server.checksum_quiet_limit(0), Duration::from_secs(5 * 60));
        let twenty_gib = 20u64 * 1024 * 1024 * 1024;
        assert!(server.checksum_quiet_limit(twenty_gib) >= Duration::from_secs(80 * 60));
        let zero_speed = server
            .with_checksum_speed(0)
            .with_command_quiet_limit(Duration::from_secs(1));
        assert_eq!(zero_speed.checksum_quiet_limit(10), Duration::from_secs(11));
    }

    #[test]
    fn timeouts_become_readable_lost_errors() {
        for kind in [io::ErrorKind::WouldBlock, io::ErrorKind::TimedOut] {
            match Error::from(io::Error::new(kind, "raw os error")) {
                Error::Lost(inner) => {
                    assert_eq!(inner.kind(), io::ErrorKind::TimedOut);
                    assert!(inner.to_string().contains("stopped responding"));
                }
                other => panic!("expected Lost, got {other:?}"),
            }
        }
    }

    #[test]
    fn overlong_shell_command_is_refused_without_connecting() {
        let server = Server::new("127.0.0.1:1".parse().unwrap());
        let command = vec![b'x'; 0x10000];
        match server.shell("FAKE", &command, Duration::from_secs(1)) {
            Err(Error::Refused(_)) => {}
            Ok(_) => panic!("expected Refused"),
            Err(other) => panic!("expected Refused, got {other:?}"),
        }
    }

    #[test]
    fn stop_flag_is_shared_by_clones_and_short_circuits_before_connecting() {
        let stop = Arc::new(AtomicBool::new(false));
        let server = Server::new("127.0.0.1:1".parse().unwrap()).with_stop(Arc::clone(&stop));
        let clone = server.clone();
        assert!(!clone.is_stopped());
        stop.store(true, Ordering::Release);
        assert!(server.is_stopped());
        assert!(clone.is_stopped());
        assert!(matches!(server.devices(), Err(Error::Stopped)));
        assert!(matches!(
            clone.shell("FAKE", b"echo hi", Duration::from_secs(1)),
            Err(Error::Stopped)
        ));
        assert!(matches!(clone.sync("FAKE"), Err(Error::Stopped)));
        assert_eq!(Error::Stopped.to_string(), "stopped");
    }

    #[test]
    fn stop_stream_keeps_partial_bytes_across_slice_timeouts_and_resets_wait() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let writer = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            sock.write_all(b"a").unwrap();
            sock.flush().unwrap();
            std::thread::sleep(Duration::from_millis(250));
            sock.write_all(b"b").unwrap();
            sock.flush().unwrap();
            std::thread::sleep(Duration::from_millis(250));
            sock.write_all(b"cd").unwrap();
            sock.flush().unwrap();
        });
        let client = TcpStream::connect(addr).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let mut reader = StopStream::new(client, Some(stop), Duration::from_millis(400)).unwrap();
        let mut buf = [0u8; 4];
        reader.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"abcd");
        writer.join().unwrap();
    }

    #[test]
    fn server_addr_parses_valid_port_and_ignores_invalid_values() {
        let default = SocketAddr::from(([127, 0, 0, 1], DEFAULT_PORT));
        assert_eq!(server_addr_from_env(None), default);
        assert_eq!(server_addr_from_env(Some("")), default);
        assert_eq!(server_addr_from_env(Some("0")), default);
        assert_eq!(server_addr_from_env(Some("abc")), default);
        assert_eq!(server_addr_from_env(Some("-1")), default);
        assert_eq!(server_addr_from_env(Some("99999")), default);
        assert_eq!(
            server_addr_from_env(Some(" 5038 ")),
            SocketAddr::from(([127, 0, 0, 1], 5038))
        );
    }
}
