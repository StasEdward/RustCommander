//! A client for the ADB server (what `adb.exe` starts and listens to on `127.0.0.1:5037`):
//! the list of devices, the files of a device through the sync service, and a few
//! commands of the device's shell for what sync cannot do (new folders, removing, renaming).
//!
//! Every operation has a connection of its own: to the server this is a local socket, and
//! it keeps the calls independent, so several threads (the listing, a copy) work at once.
//!
//! The device is not trusted: what it sends is bounded and checked, and file names come as
//! the bytes it gave. Making a path of one is the caller's business (see `remote`).

use crate::sftp::{Attrs, DirEntry, Error, NO_SUCH_FILE, PERMISSION_DENIED, Result};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

/// The port of the ADB server, unless `ANDROID_ADB_SERVER_PORT` says another.
pub const DEFAULT_PORT: u16 = 5037;
/// Most bytes of a file in one `DATA` packet (the sync protocol's limit).
const DATA_MAX: usize = 64 * 1024;
/// Longest text taken from the server or the device for one answer.
const MAX_TEXT: usize = 1 << 20;
/// Longest name of a folder's entry.
const MAX_NAME: usize = 4096;
const TIMEOUT: Duration = Duration::from_secs(60);

/// Kinds of file in a mode, as for SFTP.
const KIND_DIR: u32 = 0o040_000;
const FILE_MODE: u32 = 0o100_644;

/// Where the ADB server listens.
pub fn server_addr() -> SocketAddr {
    #[cfg(test)]
    if let Some(a) = tests::OVERRIDE.with(std::cell::Cell::get) {
        return a;
    }
    let port = std::env::var("ANDROID_ADB_SERVER_PORT")
        .ok()
        .and_then(|p| p.trim().parse::<u16>().ok())
        .filter(|p| *p != 0)
        .unwrap_or(DEFAULT_PORT);
    SocketAddr::from(([127, 0, 0, 1], port))
}

fn lost(e: io::Error) -> Error {
    match e.kind() {
        io::ErrorKind::UnexpectedEof => Error::Lost(String::new()),
        _ => Error::Lost(e.to_string()),
    }
}

/// A device the server knows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Device {
    pub serial: String,
    /// `device` when it is ready; `unauthorized`, `offline`, ... when not.
    pub state: String,
    pub model: String,
    pub product: String,
}

impl Device {
    pub fn is_ready(&self) -> bool {
        self.state == "device"
    }

    /// What the menu shows: the model (or the serial), and the state when it is not ready.
    pub fn label(&self) -> String {
        let name = if self.model.is_empty() {
            self.serial.clone()
        } else {
            format!("{} ({})", self.model.replace('_', " "), self.serial)
        };
        if self.is_ready() {
            name
        } else {
            format!("{name} - {}", self.state)
        }
    }

    /// The part of a place that says which device: `adb-` and the serial, without what a
    /// place cannot hold (`:` of an address, which would end the key).
    pub fn key(&self) -> String {
        key_of(&self.serial)
    }
}

/// See [`Device::key`].
pub fn key_of(serial: &str) -> String {
    format!("adb-{}", serial.replace([':', '\\', '/'], "_"))
}

/// The devices in the text `host:devices-l` answers.
pub fn parse_devices(text: &str) -> Vec<Device> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let serial = words.next()?.to_string();
            let state = words.next()?.to_string();
            let mut d = Device {
                serial,
                state,
                ..Device::default()
            };
            for w in words {
                if let Some(v) = w.strip_prefix("model:") {
                    d.model = v.to_string();
                } else if let Some(v) = w.strip_prefix("product:") {
                    d.product = v.to_string();
                }
            }
            Some(d)
        })
        .collect()
}

/// `text` as one word of the device's shell.
pub fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn connect_server() -> Result<TcpStream> {
    let s = TcpStream::connect_timeout(&server_addr(), Duration::from_secs(2)).map_err(|e| {
        Error::Lost(format!(
            "the ADB server does not answer ({e}); is adb.exe installed?"
        ))
    })?;
    let _ = s.set_nodelay(true);
    s.set_read_timeout(Some(TIMEOUT)).map_err(lost)?;
    s.set_write_timeout(Some(TIMEOUT)).map_err(lost)?;
    Ok(s)
}

fn read_n(s: &mut TcpStream, n: usize) -> Result<Vec<u8>> {
    let mut v = vec![0u8; n];
    s.read_exact(&mut v).map_err(lost)?;
    Ok(v)
}

fn read_u32(s: &mut TcpStream) -> Result<u32> {
    let b = read_n(s, 4)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// Sends a request of the server's protocol (four hex digits of length, then the text) and
/// reads whether it said OKAY.
fn request(s: &mut TcpStream, text: &str) -> Result<()> {
    let packet = format!("{:04x}{text}", text.len());
    s.write_all(packet.as_bytes()).map_err(lost)?;
    let status = read_n(s, 4)?;
    match &status[..] {
        b"OKAY" => Ok(()),
        b"FAIL" => Err(Error::Lost(server_text(s)?)),
        _ => Err(Error::Protocol("it is not the ADB server".into())),
    }
}

/// A text with its length in four hex digits.
fn server_text(s: &mut TcpStream) -> Result<String> {
    let len = read_n(s, 4)?;
    let len = std::str::from_utf8(&len)
        .ok()
        .and_then(|l| usize::from_str_radix(l, 16).ok())
        .filter(|l| *l <= MAX_TEXT)
        .ok_or_else(|| Error::Protocol("a length that is none".into()))?;
    Ok(String::from_utf8_lossy(&read_n(s, len)?).into_owned())
}

/// The devices the server knows.
pub fn devices() -> Result<Vec<Device>> {
    let mut s = connect_server()?;
    request(&mut s, "host:devices-l")?;
    Ok(parse_devices(&server_text(&mut s)?))
}

fn status_of(code: u32, text: String) -> Error {
    Error::Status { code, text }
}

/// An errno the device gave, as the codes the callers know.
fn errno(e: u32) -> Error {
    match e {
        2 => status_of(NO_SUCH_FILE, String::new()),
        13 | 1 => status_of(PERMISSION_DENIED, String::new()),
        _ => status_of(4, format!("error {e}")),
    }
}

/// The text of a `FAIL` of the sync service, as an error.
fn fail_text(text: &str) -> Error {
    if text.contains("No such file") {
        status_of(NO_SUCH_FILE, text.to_string())
    } else if text.contains("Permission denied") || text.contains("Operation not permitted") {
        status_of(PERMISSION_DENIED, text.to_string())
    } else {
        status_of(4, text.to_string())
    }
}

struct Inner {
    serial: String,
    /// The device has the sync requests with 64-bit sizes (`stat_v2`, `ls_v2`).
    v2: bool,
}

/// A device. Cheap to clone.
#[derive(Clone)]
pub struct Adb(Arc<Inner>);

impl std::fmt::Debug for Adb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Adb({})", self.0.serial)
    }
}

impl Adb {
    /// The device with this serial or key (see [`Device::key`]), if it is ready.
    pub fn connect(serial: &str) -> Result<Adb> {
        let found = devices()?;
        let device = found
            .iter()
            .find(|d| d.serial == serial || d.key() == serial)
            .ok_or_else(|| Error::Lost(format!("the device {serial} is not connected")))?;
        match device.state.as_str() {
            "device" => {}
            "unauthorized" => {
                return Err(Error::Lost(
                    "the device has not allowed this computer: confirm the question on its screen"
                        .into(),
                ));
            }
            other => return Err(Error::Lost(format!("the device is {other}"))),
        }
        let mut s = connect_server()?;
        request(&mut s, &format!("host-serial:{}:features", device.serial))?;
        let features = server_text(&mut s)?;
        let has = |f: &str| features.split(',').any(|x| x == f);
        Ok(Adb(Arc::new(Inner {
            serial: device.serial.clone(),
            v2: has("stat_v2") && has("ls_v2"),
        })))
    }

    pub fn serial(&self) -> &str {
        &self.0.serial
    }

    /// The device is still there, as far as is known.
    pub fn alive(&self) -> bool {
        let Ok(mut s) = connect_server() else {
            return false;
        };
        request(&mut s, &format!("host-serial:{}:get-state", self.0.serial)).is_ok()
            && server_text(&mut s).is_ok_and(|t| t.trim() == "device")
    }

    /// A stream in the sync service of the device.
    fn sync(&self) -> Result<TcpStream> {
        let mut s = connect_server()?;
        request(&mut s, &format!("host:transport:{}", self.0.serial))?;
        request(&mut s, "sync:")?;
        Ok(s)
    }

    /// Runs `command` in the device's shell: its output (errors too) and exit code.
    fn shell(&self, command: &str) -> Result<(String, i32)> {
        let mut s = connect_server()?;
        request(&mut s, &format!("host:transport:{}", self.0.serial))?;
        request(&mut s, &format!("shell:({command}) 2>&1; echo \"@@rc=$?\""))?;
        let mut out = Vec::new();
        let mut limited = (&mut s).take(MAX_TEXT as u64);
        limited.read_to_end(&mut out).map_err(lost)?;
        let text = String::from_utf8_lossy(&out).replace("\r\n", "\n");
        let (output, rc) = text
            .rsplit_once("@@rc=")
            .ok_or_else(|| Error::Protocol("the shell did not finish".into()))?;
        let rc = rc.trim().parse().unwrap_or(1);
        Ok((output.trim_end().to_string(), rc))
    }

    /// A command that has to succeed.
    fn run(&self, command: &str) -> Result<()> {
        match self.shell(command)? {
            (_, 0) => Ok(()),
            (text, _) => Err(fail_text(&text)),
        }
    }

    /// Where a panel starts: the shared storage.
    pub fn real_path(&self, path: &[u8]) -> Result<Vec<u8>> {
        if path == b"." {
            return Ok(match self.stat(b"/sdcard") {
                Ok(a) if a.is_dir() => b"/sdcard".to_vec(),
                _ => b"/".to_vec(),
            });
        }
        Ok(path.to_vec())
    }

    fn command(s: &mut TcpStream, id: &[u8; 4], arg: &[u8]) -> Result<()> {
        let mut packet = Vec::with_capacity(arg.len() + 8);
        packet.extend_from_slice(id);
        packet.extend_from_slice(&(arg.len() as u32).to_le_bytes());
        packet.extend_from_slice(arg);
        s.write_all(&packet).map_err(lost)
    }

    /// What is at `path`, `follow`: a link followed.
    fn stat_of(&self, path: &[u8], follow: bool) -> Result<Attrs> {
        if path.len() > MAX_NAME {
            return Err(status_of(4, "the path is too long".into()));
        }
        let mut s = self.sync()?;
        if self.0.v2 {
            let id = if follow { b"STA2" } else { b"LST2" };
            Self::command(&mut s, id, path)?;
            let body = read_n(&mut s, 72)?;
            let err = u32::from_le_bytes(body[4..8].try_into().unwrap_or_default());
            if err != 0 {
                return Err(errno(err));
            }
            return Ok(attrs_v2(&body[8..]));
        }
        Self::command(&mut s, b"STAT", path)?;
        let body = read_n(&mut s, 16)?;
        let word = |i: usize| u32::from_le_bytes(body[i..i + 4].try_into().unwrap_or_default());
        let (mode, size, time) = (word(4), word(8), word(12));
        if mode == 0 && size == 0 && time == 0 {
            return Err(status_of(NO_SUCH_FILE, String::new()));
        }
        Ok(Attrs {
            size: u64::from(size),
            mode,
            mtime: time,
        })
    }

    /// What is at `path`, a link followed.
    pub fn stat(&self, path: &[u8]) -> Result<Attrs> {
        let a = self.stat_of(path, true)?;
        if self.0.v2 || !a.is_link() {
            return Ok(a);
        }
        // An old device tells of the link only. A folder lists, a file does not.
        let mut below = path.to_vec();
        below.push(b'/');
        let is_dir = self.read_dir(&below, &mut |_| false).is_ok();
        let kind = if is_dir { KIND_DIR | 0o755 } else { FILE_MODE };
        Ok(Attrs { mode: kind, ..a })
    }

    /// What is at `path` itself.
    pub fn lstat(&self, path: &[u8]) -> Result<Attrs> {
        self.stat_of(path, false)
    }

    /// What the links among `paths` lead to. Errors (a broken link) give None.
    pub fn stat_all(&self, paths: &[Vec<u8>]) -> Vec<Option<Attrs>> {
        paths.iter().map(|p| self.stat(p).ok()).collect()
    }

    /// The entries of a folder, without `.` and `..`, handed to `each` as they come; it
    /// says whether to go on.
    pub fn read_dir(&self, path: &[u8], each: &mut dyn FnMut(Vec<DirEntry>) -> bool) -> Result<()> {
        let mut s = self.sync()?;
        let v2 = self.0.v2;
        Self::command(&mut s, if v2 { b"LIS2" } else { b"LIST" }, path)?;
        let mut batch: Vec<DirEntry> = Vec::new();
        let mut any = false;
        loop {
            let id = read_n(&mut s, 4)?;
            let (fixed, id_done, id_dent) = if v2 {
                (72, &b"DONE"[..], &b"DNT2"[..])
            } else {
                (16, &b"DONE"[..], &b"DENT"[..])
            };
            if id == id_done {
                break;
            }
            if id == b"FAIL" {
                let len = read_u32(&mut s)? as usize;
                if len > MAX_TEXT {
                    return Err(Error::Protocol("a long message".into()));
                }
                let text = String::from_utf8_lossy(&read_n(&mut s, len)?).into_owned();
                return Err(fail_text(&text));
            }
            if id != id_dent {
                return Err(Error::Protocol("an entry that is none".into()));
            }
            let body = read_n(&mut s, fixed)?;
            let attrs = if v2 {
                attrs_v2(&body[4..])
            } else {
                let word =
                    |i: usize| u32::from_le_bytes(body[i..i + 4].try_into().unwrap_or_default());
                Attrs {
                    mode: word(0),
                    size: u64::from(word(4)),
                    mtime: word(8),
                }
            };
            let name_len = if v2 {
                u32::from_le_bytes(body[68..72].try_into().unwrap_or_default())
            } else {
                u32::from_le_bytes(body[12..16].try_into().unwrap_or_default())
            } as usize;
            if name_len > MAX_NAME {
                return Err(Error::Protocol("a name that is too long".into()));
            }
            let name = read_n(&mut s, name_len)?;
            if matches!(&name[..], b"" | b"." | b"..") || name.contains(&b'/') {
                continue;
            }
            any = true;
            batch.push(DirEntry { name, attrs });
            if batch.len() >= 512 && !each(std::mem::take(&mut batch)) {
                return Ok(());
            }
        }
        if !batch.is_empty() {
            each(batch);
        }
        if !any {
            // The device says nothing of a folder it may not read: it is told from an empty one.
            let quoted = shell_quote(&String::from_utf8_lossy(path));
            if let Ok((_, rc)) = self.shell(&format!("test -r {quoted} && test -x {quoted}"))
                && rc != 0
            {
                return Err(status_of(PERMISSION_DENIED, String::new()));
            }
        }
        Ok(())
    }

    pub fn make_dir(&self, path: &[u8]) -> Result<()> {
        self.run(&format!(
            "mkdir {}",
            shell_quote(&String::from_utf8_lossy(path))
        ))
    }

    /// Removes an empty folder.
    pub fn remove_dir(&self, path: &[u8]) -> Result<()> {
        self.run(&format!(
            "rmdir {}",
            shell_quote(&String::from_utf8_lossy(path))
        ))
    }

    /// Removes a file, or a link (not what it leads to).
    pub fn remove_file(&self, path: &[u8]) -> Result<()> {
        self.run(&format!(
            "rm {}",
            shell_quote(&String::from_utf8_lossy(path))
        ))
    }

    /// Renames or moves. Fails when `to` exists.
    pub fn rename(&self, from: &[u8], to: &[u8]) -> Result<()> {
        let (f, t) = (
            shell_quote(&String::from_utf8_lossy(from)),
            shell_quote(&String::from_utf8_lossy(to)),
        );
        let command = format!(
            "if [ -e {t} ] || [ -L {t} ]; then echo 'name taken'; false; else mv {f} {t}; fi"
        );
        match self.shell(&command)? {
            (_, 0) => Ok(()),
            (text, _) if text.contains("name taken") => {
                Err(status_of(4, "that name is taken".into()))
            }
            (text, _) => Err(fail_text(&text)),
        }
    }

    /// Renames the file `from` in place of `to`, which may exist.
    pub fn replace(&self, from: &[u8], to: &[u8]) -> Result<()> {
        self.run(&format!(
            "mv -f {} {}",
            shell_quote(&String::from_utf8_lossy(from)),
            shell_quote(&String::from_utf8_lossy(to))
        ))
    }

    pub fn set_mode(&self, path: &[u8], mode: u32) -> Result<()> {
        self.run(&format!(
            "chmod {:o} {}",
            mode & 0o7777,
            shell_quote(&String::from_utf8_lossy(path))
        ))
    }

    /// Sets the time of a file. Devices differ in whether their `touch` can; where it
    /// cannot, the file keeps the time it was written at, which is no failure.
    pub fn set_mtime(&self, path: &[u8], mtime: u32) -> Result<()> {
        let _ = self.shell(&format!(
            "touch -d @{mtime} {}",
            shell_quote(&String::from_utf8_lossy(path))
        ));
        Ok(())
    }

    /// Opens a file for reading from its beginning.
    pub fn reader(&self, path: &[u8]) -> Result<Reader> {
        let mut s = self.sync()?;
        Self::command(&mut s, b"RECV", path)?;
        Ok(Reader {
            stream: s,
            left: 0,
            ended: false,
        })
    }

    /// Creates a file for writing; one that exists is replaced when it is finished.
    pub fn writer(&self, path: &[u8]) -> Result<Writer> {
        let mut s = self.sync()?;
        let mut arg = path.to_vec();
        arg.extend_from_slice(format!(",{FILE_MODE}").as_bytes());
        Self::command(&mut s, b"SEND", &arg)?;
        Ok(Writer {
            stream: s,
            buf: Vec::with_capacity(DATA_MAX),
        })
    }
}

/// The attributes in the part of a v2 answer after the error: dev, ino, mode, nlink, uid,
/// gid, size, atime, mtime, ctime.
fn attrs_v2(body: &[u8]) -> Attrs {
    let u32_at = |i: usize| u32::from_le_bytes(body[i..i + 4].try_into().unwrap_or_default());
    let u64_at = |i: usize| u64::from_le_bytes(body[i..i + 8].try_into().unwrap_or_default());
    let mtime = i64::from_le_bytes(body[48..56].try_into().unwrap_or_default());
    Attrs {
        mode: u32_at(16),
        size: u64_at(32),
        mtime: u32::try_from(mtime.max(0)).unwrap_or(u32::MAX),
    }
}

/// Reads a file from the device.
pub struct Reader {
    stream: TcpStream,
    /// Bytes of the current `DATA` packet not yet read.
    left: usize,
    ended: bool,
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.ended {
            return Ok(0);
        }
        while self.left == 0 {
            let id = read_n(&mut self.stream, 4)?;
            let len = read_u32(&mut self.stream)? as usize;
            match &id[..] {
                b"DATA" => {
                    if len > DATA_MAX {
                        return Err(Error::Protocol("a packet that is too long".into()).into());
                    }
                    self.left = len;
                }
                b"DONE" => {
                    self.ended = true;
                    return Ok(0);
                }
                b"FAIL" => {
                    if len > MAX_TEXT {
                        return Err(Error::Protocol("a long message".into()).into());
                    }
                    let text =
                        String::from_utf8_lossy(&read_n(&mut self.stream, len)?).into_owned();
                    self.ended = true;
                    return Err(fail_text(&text).into());
                }
                _ => return Err(Error::Protocol("a packet that is none".into()).into()),
            }
        }
        let n = buf.len().min(self.left);
        self.stream.read_exact(&mut buf[..n])?;
        self.left -= n;
        Ok(n)
    }
}

/// Writes a file to the device. The device tells how it went only at the end:
/// [`Writer::finish`].
pub struct Writer {
    stream: TcpStream,
    buf: Vec<u8>,
}

impl Writer {
    fn send_data(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let mut packet = Vec::with_capacity(self.buf.len() + 8);
        packet.extend_from_slice(b"DATA");
        packet.extend_from_slice(&(self.buf.len() as u32).to_le_bytes());
        packet.extend_from_slice(&self.buf);
        self.buf.clear();
        self.stream.write_all(&packet)
    }

    /// Ends the file and waits until the device has it whole.
    pub fn finish(mut self) -> Result<()> {
        self.send_data().map_err(lost)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as u32);
        let mut done = Vec::with_capacity(8);
        done.extend_from_slice(b"DONE");
        done.extend_from_slice(&now.to_le_bytes());
        self.stream.write_all(&done).map_err(lost)?;
        let id = read_n(&mut self.stream, 4)?;
        let len = read_u32(&mut self.stream)? as usize;
        match &id[..] {
            b"OKAY" => Ok(()),
            b"FAIL" if len <= MAX_TEXT => {
                let text = String::from_utf8_lossy(&read_n(&mut self.stream, len)?).into_owned();
                Err(fail_text(&text))
            }
            _ => Err(Error::Protocol("an answer that is none".into())),
        }
    }
}

impl Write for Writer {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let room = DATA_MAX - self.buf.len();
        let n = data.len().min(room);
        self.buf.extend_from_slice(&data[..n]);
        if self.buf.len() >= DATA_MAX {
            self.send_data()?;
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.send_data()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ----- a made-up server, to speak to ---------------------------------------------------

    use std::cell::Cell;
    use std::collections::BTreeMap;
    use std::net::TcpListener;

    thread_local! {
        pub(super) static OVERRIDE: Cell<Option<SocketAddr>> = const { Cell::new(None) };
    }

    #[derive(Default)]
    struct Fs {
        /// path -> Some(contents) for a file, None for a folder
        nodes: BTreeMap<String, Option<Vec<u8>>>,
    }

    fn read_exact(s: &mut TcpStream, n: usize) -> Option<Vec<u8>> {
        let mut v = vec![0; n];
        s.read_exact(&mut v).ok()?;
        Some(v)
    }

    fn mode_of(fs: &Fs, path: &str) -> Option<(u32, u64)> {
        match fs.nodes.get(path)? {
            Some(data) => Some((0o100_644, data.len() as u64)),
            None => Some((0o040_755, 0)),
        }
    }

    fn v2_body(mode: u32, size: u64) -> Vec<u8> {
        // dev(8) ino(8) mode(4) nlink uid gid (12) size(8) atime mtime ctime (24) = 64
        let mut out = vec![0u8; 64];
        out[16..20].copy_from_slice(&mode.to_le_bytes());
        out[32..40].copy_from_slice(&size.to_le_bytes());
        out[48..56].copy_from_slice(&1_700_000_000i64.to_le_bytes());
        out
    }

    /// Serves one connection of the made-up server.
    fn serve(mut s: TcpStream, fs: std::sync::Arc<Mutex<Fs>>, v2: bool) {
        let say = |s: &mut TcpStream, text: &str| {
            let _ = s.write_all(format!("OKAY{:04x}{text}", text.len()).as_bytes());
        };
        loop {
            let Some(len) = read_exact(&mut s, 4) else {
                return;
            };
            let len = usize::from_str_radix(std::str::from_utf8(&len).unwrap(), 16).unwrap();
            let cmd = String::from_utf8(read_exact(&mut s, len).unwrap()).unwrap();
            if cmd == "host:devices-l" {
                say(&mut s, "FAKE0001 device model:Fake_Phone product:fake\n");
            } else if cmd.ends_with(":features") {
                say(&mut s, if v2 { "cmd,stat_v2,ls_v2" } else { "cmd" });
            } else if cmd.ends_with(":get-state") {
                say(&mut s, "device\n");
            } else if let Some(sh) = cmd.strip_prefix("shell:") {
                let _ = s.write_all(b"OKAY");
                let out = if sh.contains("name taken") {
                    "\r\nname taken\r\n@@rc=1\r\n"
                } else if sh.contains("rmdir") {
                    "rmdir: 'x': No such file or directory\n@@rc=1\n"
                } else {
                    "@@rc=0\n"
                };
                let _ = s.write_all(out.as_bytes());
                return;
            } else if cmd.starts_with("host:transport:") {
                let _ = s.write_all(b"OKAY");
            } else if cmd == "sync:" {
                let _ = s.write_all(b"OKAY");
                sync_loop(&mut s, &fs, v2);
                return;
            } else {
                let _ = s.write_all(b"FAIL0007unknown");
                return;
            }
        }
    }

    fn sync_loop(s: &mut TcpStream, fs: &Mutex<Fs>, v2: bool) {
        while let Some(head) = read_exact(s, 8) {
            let id = head[..4].to_vec();
            let len = u32::from_le_bytes(head[4..8].try_into().unwrap()) as usize;
            let arg = String::from_utf8(read_exact(s, len).unwrap()).unwrap();
            let fs_guard = fs.lock().unwrap();
            match &id[..] {
                b"STA2" | b"LST2" => {
                    let mut out = id.clone();
                    match mode_of(&fs_guard, &arg) {
                        Some((m, z)) => {
                            out.extend_from_slice(&0u32.to_le_bytes());
                            out.extend(v2_body(m, z));
                        }
                        None => {
                            out.extend_from_slice(&2u32.to_le_bytes());
                            out.extend(vec![0u8; 64]);
                        }
                    }
                    s.write_all(&out).unwrap();
                }
                b"STAT" => {
                    let (m, z) = mode_of(&fs_guard, &arg).unwrap_or((0, 0));
                    let mut out = b"STAT".to_vec();
                    for w in [m, z as u32, if m == 0 { 0 } else { 1_700_000_000 }] {
                        out.extend_from_slice(&w.to_le_bytes());
                    }
                    s.write_all(&out).unwrap();
                }
                b"LIST" | b"LIS2" => {
                    let prefix = format!("{}/", arg.trim_end_matches('/'));
                    for (p, node) in fs_guard.nodes.iter() {
                        let Some(name) = p.strip_prefix(&prefix) else {
                            continue;
                        };
                        if name.contains('/') {
                            continue;
                        }
                        let (m, z) = match node {
                            Some(d) => (0o100_644u32, d.len() as u64),
                            None => (0o040_755, 0),
                        };
                        let mut out = Vec::new();
                        if v2 {
                            out.extend_from_slice(b"DNT2");
                            out.extend_from_slice(&0u32.to_le_bytes());
                            out.extend(v2_body(m, z));
                            out.extend_from_slice(&(name.len() as u32).to_le_bytes());
                        } else {
                            out.extend_from_slice(b"DENT");
                            for w in [m, z as u32, 1_700_000_000] {
                                out.extend_from_slice(&w.to_le_bytes());
                            }
                            out.extend_from_slice(&(name.len() as u32).to_le_bytes());
                        }
                        out.extend_from_slice(name.as_bytes());
                        s.write_all(&out).unwrap();
                    }
                    let mut done = b"DONE".to_vec();
                    done.extend(vec![0u8; if v2 { 72 } else { 16 }]);
                    s.write_all(&done).unwrap();
                    return;
                }
                b"RECV" => {
                    match fs_guard.nodes.get(&arg) {
                        Some(Some(data)) => {
                            for chunk in data.chunks(DATA_MAX) {
                                s.write_all(b"DATA").unwrap();
                                s.write_all(&(chunk.len() as u32).to_le_bytes()).unwrap();
                                s.write_all(chunk).unwrap();
                            }
                            s.write_all(b"DONE\0\0\0\0").unwrap();
                        }
                        _ => {
                            let msg = b"open failed: No such file or directory";
                            s.write_all(b"FAIL").unwrap();
                            s.write_all(&(msg.len() as u32).to_le_bytes()).unwrap();
                            s.write_all(msg).unwrap();
                        }
                    }
                    return;
                }
                b"SEND" => {
                    let path = arg.rsplit_once(',').unwrap().0.to_string();
                    drop(fs_guard);
                    let mut data = Vec::new();
                    loop {
                        let h = read_exact(s, 8).unwrap();
                        let n = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
                        match &h[..4] {
                            b"DATA" => data.extend(read_exact(s, n).unwrap()),
                            b"DONE" => break,
                            _ => panic!("a packet that is none"),
                        }
                    }
                    fs.lock().unwrap().nodes.insert(path, Some(data));
                    s.write_all(b"OKAY\0\0\0\0").unwrap();
                    return;
                }
                _ => return,
            }
        }
    }

    /// Runs the made-up server for this thread's calls; the fs it serves comes back.
    fn fake(v2: bool) -> std::sync::Arc<Mutex<Fs>> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        OVERRIDE.with(|o| o.set(listener.local_addr().ok()));
        let fs = std::sync::Arc::new(Mutex::new(Fs::default()));
        {
            let mut f = fs.lock().unwrap();
            f.nodes.insert("/sdcard".into(), None);
            f.nodes.insert("/sdcard/DCIM".into(), None);
            f.nodes
                .insert("/sdcard/a.txt".into(), Some(b"hello".to_vec()));
            f.nodes
                .insert("/sdcard/big.bin".into(), Some(vec![7u8; 200_000]));
        }
        let theirs = fs.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { return };
                let fs = theirs.clone();
                std::thread::spawn(move || serve(conn, fs, v2));
            }
        });
        fs
    }

    use std::sync::Mutex;

    fn both_versions(check: impl Fn(&Adb, &Mutex<Fs>)) {
        for v2 in [true, false] {
            let fs = fake(v2);
            let found = devices().unwrap();
            assert_eq!(found.len(), 1);
            let adb = Adb::connect(&found[0].key()).unwrap();
            assert_eq!(adb.serial(), "FAKE0001");
            assert_eq!(adb.0.v2, v2);
            assert!(adb.alive());
            check(&adb, &fs);
        }
    }

    #[test]
    fn files_are_listed_and_stat() {
        both_versions(|adb, _| {
            assert_eq!(adb.real_path(b".").unwrap(), b"/sdcard");
            let mut names = Vec::new();
            adb.read_dir(b"/sdcard", &mut |e| {
                names.extend(
                    e.into_iter()
                        .map(|e| (e.name, e.attrs.is_dir(), e.attrs.size)),
                );
                true
            })
            .unwrap();
            names.sort();
            assert_eq!(
                names,
                vec![
                    (b"DCIM".to_vec(), true, 0),
                    (b"a.txt".to_vec(), false, 5),
                    (b"big.bin".to_vec(), false, 200_000),
                ]
            );
            assert_eq!(adb.stat(b"/sdcard/a.txt").unwrap().size, 5);
            assert!(adb.lstat(b"/sdcard/DCIM").unwrap().is_dir());
            assert!(adb.stat(b"/sdcard/none").unwrap_err().is_missing());
        });
    }

    #[test]
    fn contents_go_both_ways() {
        both_versions(|adb, fs| {
            let mut got = Vec::new();
            adb.reader(b"/sdcard/big.bin")
                .unwrap()
                .read_to_end(&mut got)
                .unwrap();
            assert_eq!(got, vec![7u8; 200_000]);
            let mut w = adb.writer(b"/sdcard/new.bin").unwrap();
            let data: Vec<u8> = (0..150_000u32).map(|i| (i % 251) as u8).collect();
            w.write_all(&data).unwrap();
            w.finish().unwrap();
            assert_eq!(
                fs.lock().unwrap().nodes["/sdcard/new.bin"].as_deref(),
                Some(&data[..])
            );
            let mut r = adb.reader(b"/sdcard/none").unwrap();
            let e = r.read(&mut [0u8; 8]).unwrap_err();
            assert!(e.to_string().contains("not there"), "{e}");
        });
    }

    #[test]
    fn shell_commands_report_how_they_went() {
        both_versions(|adb, _| {
            adb.make_dir(b"/sdcard/x").unwrap();
            assert!(adb.remove_dir(b"/sdcard/x").unwrap_err().is_missing());
            let e = adb.rename(b"/sdcard/a", b"/sdcard/b").unwrap_err();
            assert_eq!(e.to_string(), "The server says: that name is taken");
            adb.replace(b"/sdcard/a", b"/sdcard/b").unwrap();
            adb.set_mtime(b"/sdcard/a", 5).unwrap();
        });
    }

    /// With a real device connected and allowed: `cargo test -p sc-core live_device -- --ignored --nocapture`.
    /// Only reads.
    #[test]
    #[ignore = "needs a device"]
    fn live_device() {
        let found = devices().expect("the ADB server");
        println!("{found:?}");
        let device = found.iter().find(|d| d.is_ready()).expect("a ready device");
        let adb = Adb::connect(&device.serial).unwrap();
        println!("v2: {}", adb.0.v2);
        let home = adb.real_path(b".").unwrap();
        println!("home: {}", String::from_utf8_lossy(&home));
        let mut all = Vec::new();
        adb.read_dir(&home, &mut |e| {
            all.extend(e);
            true
        })
        .unwrap();
        for e in all.iter().take(15) {
            println!(
                "{:>12} {} {}",
                e.attrs.size,
                crate::sftp::mode_text(e.attrs.mode),
                String::from_utf8_lossy(&e.name)
            );
        }
        assert!(!all.is_empty());
        let (out, rc) = adb.shell("echo hi").unwrap();
        assert_eq!((out.as_str(), rc), ("hi", 0));
        let file = all
            .iter()
            .find(|e| e.attrs.is_file() && e.attrs.size > 0 && e.attrs.size < 5_000_000);
        if let Some(f) = file {
            let mut path = home.clone();
            path.push(b'/');
            path.extend_from_slice(&f.name);
            let mut got = Vec::new();
            adb.reader(&path).unwrap().read_to_end(&mut got).unwrap();
            assert_eq!(got.len() as u64, f.attrs.size);
            println!(
                "read {} bytes of {}",
                got.len(),
                String::from_utf8_lossy(&f.name)
            );
        }
    }

    /// Writes one small file of its own to a real device, and removes it again.
    #[test]
    #[ignore = "needs a device"]
    fn live_device_writes() {
        let found = devices().expect("the ADB server");
        let device = found.iter().find(|d| d.is_ready()).expect("a ready device");
        let adb = Adb::connect(&device.serial).unwrap();
        let id = std::process::id();
        let dir = format!("/sdcard/rc-adb-test-{id}").into_bytes();
        let file = [&dir[..], b"/a.bin"].concat();
        let other = [&dir[..], b"/b.bin"].concat();
        adb.make_dir(&dir).unwrap();
        let data: Vec<u8> = (0..300_000u32).map(|i| (i % 253) as u8).collect();
        let mut w = adb.writer(&file).unwrap();
        w.write_all(&data).unwrap();
        w.finish().unwrap();
        assert_eq!(adb.stat(&file).unwrap().size, 300_000);
        let mut back = Vec::new();
        adb.reader(&file).unwrap().read_to_end(&mut back).unwrap();
        assert_eq!(back, data);
        adb.rename(&file, &other).unwrap();
        assert!(adb.lstat(&file).unwrap_err().is_missing());
        adb.make_dir(&[&dir[..], b"/it's here"].concat()).unwrap();
        assert!(
            adb.rename(&other, &[&dir[..], b"/it's here"].concat())
                .is_err()
        );
        adb.replace(&other, &file).unwrap();
        adb.set_mtime(&file, 1_600_000_000).unwrap();
        println!("mtime after set_mtime: {}", adb.stat(&file).unwrap().mtime);
        adb.remove_file(&file).unwrap();
        adb.remove_dir(&[&dir[..], b"/it's here"].concat()).unwrap();
        adb.remove_dir(&dir).unwrap();
        assert!(adb.lstat(&dir).unwrap_err().is_missing());
    }

    #[test]
    #[ignore = "needs a device"]
    fn live_device_root() {
        let found = devices().expect("the ADB server");
        let device = found.iter().find(|d| d.is_ready()).expect("a ready device");
        let adb = Adb::connect(&device.serial).unwrap();
        for dir in [
            "/",
            "/system",
            "/data",
            "/vendor",
            "/storage",
            "/storage/emulated/0",
        ] {
            let mut all = Vec::new();
            let r = adb.read_dir(dir.as_bytes(), &mut |e| {
                all.extend(e);
                true
            });
            let names: Vec<String> = all
                .iter()
                .take(12)
                .map(|e| {
                    format!(
                        "{}{}",
                        String::from_utf8_lossy(&e.name),
                        if e.attrs.is_link() { "@" } else { "" }
                    )
                })
                .collect();
            println!(
                "{dir}: {:?} {} entries {names:?}",
                r.map_err(|e| e.to_string()),
                all.len()
            );
        }
    }

    #[test]
    fn devices_are_read_from_the_listing() {
        let text = "R58M123           device usb:1-1 product:beyond1 model:SM_G973F device:beyond1 transport_id:3\n\
                    192.168.1.5:5555  unauthorized transport_id:4\n";
        let d = parse_devices(text);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].serial, "R58M123");
        assert!(d[0].is_ready());
        assert_eq!(d[0].model, "SM_G973F");
        assert_eq!(d[0].label(), "SM G973F (R58M123)");
        assert_eq!(d[1].serial, "192.168.1.5:5555");
        assert_eq!(d[1].label(), "192.168.1.5:5555 - unauthorized");
        assert_eq!(d[1].key(), "adb-192.168.1.5_5555");
    }

    #[test]
    fn shell_words_are_quoted() {
        assert_eq!(shell_quote("/sdcard/a b"), "'/sdcard/a b'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
    }

    #[test]
    fn v2_attributes_are_taken_apart() {
        let mut body = vec![0u8; 64];
        body[16..20].copy_from_slice(&0o040_755u32.to_le_bytes());
        body[32..40].copy_from_slice(&(5u64 << 32).to_le_bytes());
        body[48..56].copy_from_slice(&1_700_000_000i64.to_le_bytes());
        let a = attrs_v2(&body);
        assert!(a.is_dir());
        assert_eq!(a.size, 5 << 32);
        assert_eq!(a.mtime, 1_700_000_000);
    }

    #[test]
    fn errors_are_the_codes_callers_know() {
        assert!(errno(2).is_missing());
        assert!(fail_text("open failed: No such file or directory").is_missing());
        assert!(matches!(
            fail_text("Permission denied"),
            Error::Status {
                code: PERMISSION_DENIED,
                ..
            }
        ));
    }
}
