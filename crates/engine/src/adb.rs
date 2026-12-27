//! A small client for the adb server that Google's platform-tools run on this computer.
//!
//! Talking to the server directly lets one connection copy many files, instead of
//! starting an `adb pull` process for each one.

use std::fmt;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const MAX_CHUNK: usize = 64 * 1024;
/// How long a sync connection may stay silent before it is treated as lost.
const DEFAULT_QUIET_LIMIT: Duration = Duration::from_secs(60);
/// The longest shell command we send. The protocol allows 65,535 bytes.
pub const MAX_COMMAND: usize = 30_000;

#[derive(Debug)]
pub enum Error {
    /// The phone or the adb server went away. Nothing more can be copied on this connection.
    Lost(io::Error),
    /// The phone or the adb server answered, and the answer was no.
    Refused(String),
    /// Writing on this computer failed.
    Local(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Lost(e) => write!(f, "lost the connection to the phone ({e})"),
            Error::Refused(m) => write!(f, "{m}"),
            Error::Local(e) => write!(f, "could not write on this computer ({e})"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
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
}

pub struct ShellOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub status: u8,
}

impl Server {
    pub fn new(addr: SocketAddr) -> Self {
        Server { addr, quiet_limit: DEFAULT_QUIET_LIMIT }
    }

    /// Sets how long a sync connection may stay silent before it is treated as lost.
    pub fn with_quiet_limit(mut self, limit: Duration) -> Self {
        self.quiet_limit = limit;
        self
    }

    fn connect(&self) -> Result<TcpStream> {
        let stream = TcpStream::connect_timeout(&self.addr, Duration::from_secs(5))?;
        stream.set_nodelay(true)?;
        Ok(stream)
    }

    pub fn is_running(&self) -> bool {
        self.connect().is_ok()
    }

    pub fn devices(&self) -> Result<Vec<Device>> {
        let mut stream = self.connect()?;
        request(&mut stream, b"host:devices-l")?;
        let list = read_hex_block(&mut stream)?;
        Ok(parse_devices(&String::from_utf8_lossy(&list)))
    }

    fn open(&self, serial: &str, service: &[u8], read_timeout: Option<Duration>) -> Result<TcpStream> {
        let mut stream = self.connect()?;
        if let Some(limit) = read_timeout {
            stream.set_read_timeout(Some(limit))?;
        }
        request(&mut stream, format!("host:transport:{serial}").as_bytes()).map_err(lost_if_refused)?;
        request(&mut stream, service).map_err(lost_if_refused)?;
        Ok(stream)
    }

    /// Runs a command on the phone. A connection that ends before the phone reports an
    /// exit status is an error, so a cut-off listing can never look like a complete one.
    pub fn shell(&self, serial: &str, command: &[u8]) -> Result<ShellOutput> {
        let mut service = b"shell,v2,raw:".to_vec();
        service.extend_from_slice(command);
        let mut stream = self.open(serial, &service, None)?;
        let mut out = ShellOutput { stdout: Vec::new(), stderr: Vec::new(), status: 0 };
        loop {
            let mut head = [0u8; 5];
            stream.read_exact(&mut head)?;
            let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]);
            let mut packet = (&mut stream).take(u64::from(len));
            match head[0] {
                1 => { packet.read_to_end(&mut out.stdout)?; }
                2 => { packet.read_to_end(&mut out.stderr)?; }
                3 => {
                    let mut status = [0u8; 1];
                    packet.read_exact(&mut status)?;
                    out.status = status[0];
                    return Ok(out);
                }
                _ => { io::copy(&mut packet, &mut io::sink())?; }
            }
            if packet.limit() != 0 {
                return Err(protocol_error("the phone stopped in the middle of a reply"));
            }
        }
    }

    pub fn sync(&self, serial: &str) -> Result<Sync> {
        Ok(Sync { stream: self.open(serial, b"sync:", Some(self.quiet_limit))? })
    }
}

/// A connection that copies files, one after another.
pub struct Sync {
    stream: TcpStream,
}

impl Sync {
    /// Sends the contents of one phone file to `sink`, piece by piece.
    /// After any error, drop this connection and open a new one.
    pub fn receive(&mut self, path: &[u8], mut sink: impl FnMut(&[u8]) -> io::Result<()>) -> Result<()> {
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
                    sink(&buffer[..len]).map_err(Error::Local)?;
                }
                b"FAIL" => {
                    self.stream.read_exact(&mut buffer[..len])?;
                    return Err(Error::Refused(String::from_utf8_lossy(&buffer[..len]).into_owned()));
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

fn request(stream: &mut TcpStream, service: &[u8]) -> Result<()> {
    if service.len() > 0xffff {
        return Err(Error::Refused("the request to the phone was too long".into()));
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
            Err(Error::Refused(String::from_utf8_lossy(&reason).into_owned()))
        }
        _ => Err(protocol_error("port 5037 is answered by something other than adb")),
    }
}

fn read_hex_block(stream: &mut TcpStream) -> Result<Vec<u8>> {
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
            Some(Device { serial, state, model })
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

/// Looks for adb beside this program, then in Android Studio's usual folders, then on the PATH.
pub fn find_adb() -> PathBuf {
    let name = if cfg!(windows) { "adb.exe" } else { "adb" };
    let mut places = Vec::new();
    if let Some(folder) = std::env::current_exe().ok().as_deref().and_then(Path::parent) {
        places.push(folder.join(name));
        places.push(folder.join("platform-tools").join(name));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        places.push(Path::new(&local).join("Android/Sdk/platform-tools").join(name));
    }
    if let Some(home) = std::env::var_os("HOME") {
        places.push(Path::new(&home).join("Library/Android/sdk/platform-tools").join(name));
    }
    places.into_iter().find(|p| p.is_file()).unwrap_or_else(|| PathBuf::from(name))
}

pub fn start_server(adb: &Path) -> io::Result<()> {
    let output = Command::new(adb).arg("start-server").output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(String::from_utf8_lossy(&output.stderr).trim().to_string()))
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
        assert_eq!(devices[1], Device { serial: "ABC".into(), state: "unauthorized".into(), model: None });
    }

    #[test]
    fn quotes_awkward_paths() {
        assert_eq!(quote(b"it's $HOME"), b"'it'\\''s $HOME'");
    }
}
