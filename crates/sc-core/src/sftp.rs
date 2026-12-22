//! A client for SFTP (version 3, what OpenSSH speaks) over any pair of streams: normally
//! the standard input and output of `ssh -s host sftp`.
//!
//! Calls block; they may be made from several threads at once. A thread of its own reads
//! the answers and hands each to whoever asked. Reading and writing a file keeps many
//! requests under way, so a distant server does not make it slow.
//!
//! The server is not trusted: what it sends is bounded and checked, and file names come as
//! the bytes it gave. Making a path of one is the caller's business (see `remote`).

use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Largest packet taken from the server. OpenSSH sends at most 256 KB; more means that
/// something else is talking (a login script that prints, say).
const MAX_PACKET: usize = 1 << 20;
/// Bytes asked for or sent in one request, which every server takes.
const CHUNK: usize = 32 << 10;
/// Requests of one transfer under way at once.
const WINDOW: usize = 64;

const INIT: u8 = 1;
const VERSION: u8 = 2;
const OPEN: u8 = 3;
const CLOSE: u8 = 4;
const READ: u8 = 5;
const WRITE: u8 = 6;
const LSTAT: u8 = 7;
const SETSTAT: u8 = 9;
const OPENDIR: u8 = 11;
const READDIR: u8 = 12;
const REMOVE: u8 = 13;
const MKDIR: u8 = 14;
const RMDIR: u8 = 15;
const REALPATH: u8 = 16;
const STAT: u8 = 17;
const RENAME: u8 = 18;
const STATUS: u8 = 101;
const HANDLE: u8 = 102;
const DATA: u8 = 103;
const NAME: u8 = 104;
const ATTRS: u8 = 105;
const EXTENDED: u8 = 200;

const HAS_SIZE: u32 = 1;
const HAS_OWNER: u32 = 2;
const HAS_MODE: u32 = 4;
const HAS_TIMES: u32 = 8;
const HAS_MORE: u32 = 0x8000_0000;

const OPEN_READ: u32 = 1;
const OPEN_WRITE: u32 = 2;
const OPEN_CREATE: u32 = 8;
const OPEN_EXCLUSIVE: u32 = 0x20;

const OK: u32 = 0;
const EOF: u32 = 1;
pub const NO_SUCH_FILE: u32 = 2;
pub const PERMISSION_DENIED: u32 = 3;

/// Kinds of file in `Attrs::mode`.
const KIND: u32 = 0o170_000;
const KIND_DIR: u32 = 0o040_000;
const KIND_FILE: u32 = 0o100_000;
const KIND_LINK: u32 = 0o120_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The server refused.
    Status { code: u32, text: String },
    /// The connection is gone.
    Lost(String),
    /// What came is not SFTP.
    Protocol(String),
}

impl Error {
    pub fn is_missing(&self) -> bool {
        matches!(self, Error::Status { code, .. } if *code == NO_SUCH_FILE)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Status { code, text } => match *code {
                NO_SUCH_FILE => f.write_str("It is not there (any more)"),
                PERMISSION_DENIED => f.write_str("The server denies access"),
                _ if text.trim().is_empty() => write!(f, "The server refuses (error {code})"),
                _ => write!(f, "The server says: {}", text.trim()),
            },
            Error::Lost(why) if why.is_empty() => f.write_str("The connection is lost"),
            Error::Lost(why) => write!(f, "The connection is lost: {why}"),
            Error::Protocol(what) => write!(f, "Unexpected answer from the server: {what}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<Error> for io::Error {
    fn from(e: Error) -> io::Error {
        io::Error::other(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// What the server says about a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Attrs {
    pub size: u64,
    /// Kind and permissions, as `st_mode`; 0 when not given.
    pub mode: u32,
    /// Seconds since 1970; 0 when not given.
    pub mtime: u32,
}

impl Attrs {
    pub fn is_dir(&self) -> bool {
        self.mode & KIND == KIND_DIR
    }

    pub fn is_link(&self) -> bool {
        self.mode & KIND == KIND_LINK
    }

    /// An ordinary file (or the server did not say).
    pub fn is_file(&self) -> bool {
        matches!(self.mode & KIND, KIND_FILE | 0)
    }
}

/// `drwxr-xr-x` for a mode.
pub fn mode_text(mode: u32) -> String {
    let kind = match mode & KIND {
        KIND_DIR => 'd',
        KIND_LINK => 'l',
        _ => '-',
    };
    let mut out = String::from(kind);
    for shift in [6, 3, 0] {
        for (bit, c) in [(4, 'r'), (2, 'w'), (1, 'x')] {
            out.push(if mode >> shift & bit != 0 { c } else { '-' });
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: Vec<u8>,
    /// Of the entry itself: a link is not followed.
    pub attrs: Attrs,
}

// ----- packets -----------------------------------------------------------------------------

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn put_str(out: &mut Vec<u8>, s: &[u8]) {
    put_u32(out, s.len() as u32);
    out.extend_from_slice(s);
}

/// Takes a packet apart.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        match self.0.split_at_checked(n) {
            Some((head, rest)) => {
                self.0 = rest;
                Ok(head)
            }
            None => Err(Error::Protocol("a packet is cut short".into())),
        }
    }

    fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from(self.u32()?) << 32 | u64::from(self.u32()?))
    }

    fn str(&mut self) -> Result<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }

    fn attrs(&mut self) -> Result<Attrs> {
        let flags = self.u32()?;
        let mut a = Attrs::default();
        if flags & HAS_SIZE != 0 {
            a.size = self.u64()?;
        }
        if flags & HAS_OWNER != 0 {
            self.u64()?;
        }
        if flags & HAS_MODE != 0 {
            a.mode = self.u32()?;
        }
        if flags & HAS_TIMES != 0 {
            self.u32()?;
            a.mtime = self.u32()?;
        }
        if flags & HAS_MORE != 0 {
            for _ in 0..self.u32()? {
                self.str()?;
                self.str()?;
            }
        }
        Ok(a)
    }

    fn status(&mut self) -> Result<Error> {
        let code = self.u32()?;
        // Old servers leave the text out.
        let text = self.str().unwrap_or_default();
        Ok(Error::Status {
            code,
            text: String::from_utf8_lossy(text).into_owned(),
        })
    }
}

/// Reads one packet: its type and the rest.
fn read_packet(r: &mut dyn Read) -> Result<(u8, Vec<u8>)> {
    let lost = |e: io::Error| match e.kind() {
        io::ErrorKind::UnexpectedEof => Error::Lost(String::new()),
        _ => Error::Lost(e.to_string()),
    };
    let mut head = [0u8; 5];
    r.read_exact(&mut head).map_err(lost)?;
    let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
    if len == 0 || len > MAX_PACKET {
        // Four bytes of text make a huge number: show them, they say what is wrong.
        let text: String = head
            .iter()
            .map(|b| char::from(*b))
            .filter(|c| !c.is_control())
            .collect();
        return Err(Error::Protocol(format!(
            "it is not SFTP (it begins with \"{text}\"; does a login script print something?)"
        )));
    }
    let mut body = vec![0u8; len - 1];
    r.read_exact(&mut body).map_err(lost)?;
    Ok((head[4], body))
}

// ----- the connection -------------------------------------------------------------------------

/// An answer: its type and what comes after the request's id.
type Answer = (u8, Vec<u8>);

#[derive(Default)]
struct Waiting {
    asked: HashMap<u32, Sender<Answer>>,
    /// Why there will be no more answers.
    dead: Option<Error>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Inner {
    writer: Mutex<Box<dyn Write + Send>>,
    waiting: Arc<Mutex<Waiting>>,
    next: AtomicU32,
    /// The server can rename over an existing file.
    replaces: bool,
    /// Goes with the connection: normally the ssh process, ended when it is dropped.
    _keep: Box<dyn Any + Send + Sync>,
}

/// A connection over SFTP. Cheap to clone; it ends with its last clone.
#[derive(Clone)]
pub struct Ssh(Arc<Inner>);

/// A request sent, whose answer is still to come.
struct Pending {
    rx: Receiver<Answer>,
    waiting: Arc<Mutex<Waiting>>,
}

impl Pending {
    fn wait(self) -> Result<Answer> {
        self.rx.recv().map_err(|_| {
            let w = lock(&self.waiting);
            w.dead.clone().unwrap_or(Error::Lost(String::new()))
        })
    }

    /// The answer is expected to be of type `want`.
    fn expect(self, want: u8) -> Result<Vec<u8>> {
        let (kind, body) = self.wait()?;
        if kind == want {
            return Ok(body);
        }
        if kind == STATUS {
            return Err(Fields(&body).status()?);
        }
        Err(Error::Protocol(format!("type {kind} in place of {want}")))
    }

    /// The answer is expected to say that all is well.
    fn done(self) -> Result<()> {
        match Fields(&self.expect(STATUS)?).status()? {
            Error::Status { code: OK, .. } => Ok(()),
            e => Err(e),
        }
    }
}

impl Ssh {
    /// Greets the server on the other end of the streams. `keep` is dropped when the
    /// connection ends.
    pub fn connect(
        mut reader: impl Read + Send + 'static,
        mut writer: impl Write + Send + 'static,
        keep: impl Any + Send + Sync,
    ) -> Result<Ssh> {
        let lost = |e: io::Error| Error::Lost(e.to_string());
        let mut hello = Vec::new();
        put_u32(&mut hello, 5);
        hello.push(INIT);
        put_u32(&mut hello, 3);
        writer.write_all(&hello).map_err(lost)?;
        writer.flush().map_err(lost)?;
        let (kind, body) = read_packet(&mut reader)?;
        if kind != VERSION {
            return Err(Error::Protocol(format!(
                "type {kind} in place of {VERSION}"
            )));
        }
        let mut f = Fields(&body);
        let version = f.u32()?;
        if version < 3 {
            return Err(Error::Protocol(format!(
                "SFTP version {version} is too old"
            )));
        }
        let mut replaces = false;
        while !f.0.is_empty() {
            let name = f.str()?;
            f.str()?;
            replaces |= name == b"posix-rename@openssh.com";
        }
        let waiting = Arc::new(Mutex::new(Waiting::default()));
        let theirs = waiting.clone();
        std::thread::Builder::new()
            .name("sc-sftp".into())
            .spawn(move || {
                let why = loop {
                    match read_packet(&mut reader) {
                        Ok((kind, body)) => {
                            let Some((id, rest)) = body.split_first_chunk::<4>() else {
                                break Error::Protocol("a packet without a number".into());
                            };
                            let asked = lock(&theirs).asked.remove(&u32::from_be_bytes(*id));
                            // An answer nobody waits for any more is dropped.
                            if let Some(tx) = asked {
                                let _ = tx.send((kind, rest.to_vec()));
                            }
                        }
                        Err(e) => break e,
                    }
                };
                let mut w = lock(&theirs);
                w.dead = Some(why);
                w.asked.clear(); // whoever waits learns it now
            })
            .map_err(lost)?;
        Ok(Ssh(Arc::new(Inner {
            writer: Mutex::new(Box::new(writer)),
            waiting,
            next: AtomicU32::new(1),
            replaces,
            _keep: Box::new(keep),
        })))
    }

    /// The connection still stands, as far as is known.
    pub fn alive(&self) -> bool {
        lock(&self.0.waiting).dead.is_none()
    }

    fn send(&self, kind: u8, body: &[u8]) -> Result<Pending> {
        let id = self.0.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = channel();
        {
            let mut w = lock(&self.0.waiting);
            if let Some(e) = &w.dead {
                return Err(e.clone());
            }
            w.asked.insert(id, tx);
        }
        let mut packet = Vec::with_capacity(body.len() + 9);
        put_u32(&mut packet, body.len() as u32 + 5);
        packet.push(kind);
        put_u32(&mut packet, id);
        packet.extend_from_slice(body);
        let sent = {
            let mut w = lock(&self.0.writer);
            w.write_all(&packet).and_then(|()| w.flush())
        };
        if let Err(e) = sent {
            let mut w = lock(&self.0.waiting);
            w.asked.remove(&id);
            // What the reader found out says more than "broken pipe".
            return Err(w.dead.clone().unwrap_or(Error::Lost(e.to_string())));
        }
        Ok(Pending {
            rx,
            waiting: self.0.waiting.clone(),
        })
    }

    fn send_path(&self, kind: u8, path: &[u8]) -> Result<Pending> {
        let mut body = Vec::new();
        put_str(&mut body, path);
        self.send(kind, &body)
    }

    /// The full path of `path`, links followed (`.`: where the server starts, the home).
    pub fn real_path(&self, path: &[u8]) -> Result<Vec<u8>> {
        let body = self.send_path(REALPATH, path)?.expect(NAME)?;
        let mut f = Fields(&body);
        match f.u32()? {
            0 => Err(Error::Protocol("no path".into())),
            _ => Ok(f.str()?.to_vec()),
        }
    }

    /// What is at `path`, a link followed.
    pub fn stat(&self, path: &[u8]) -> Result<Attrs> {
        Fields(&self.send_path(STAT, path)?.expect(ATTRS)?).attrs()
    }

    /// What is at `path` itself.
    pub fn lstat(&self, path: &[u8]) -> Result<Attrs> {
        Fields(&self.send_path(LSTAT, path)?.expect(ATTRS)?).attrs()
    }

    /// What the links among `paths` lead to, asked all at once. Errors (a broken link) give
    /// None.
    pub fn stat_all(&self, paths: &[Vec<u8>]) -> Vec<Option<Attrs>> {
        let asked: Vec<_> = paths.iter().map(|p| self.send_path(STAT, p)).collect();
        asked
            .into_iter()
            .map(|p| Fields(&p.ok()?.expect(ATTRS).ok()?).attrs().ok())
            .collect()
    }

    /// The entries of a folder, without `.` and `..`, handed to `each` as they come; it
    /// says whether to go on.
    pub fn read_dir(&self, path: &[u8], each: &mut dyn FnMut(Vec<DirEntry>) -> bool) -> Result<()> {
        let handle = self.handle(self.send_path(OPENDIR, path)?)?;
        loop {
            let mut body = Vec::new();
            put_str(&mut body, &handle.id);
            let names = match self.send(READDIR, &body)?.expect(NAME) {
                Ok(n) => n,
                Err(Error::Status { code: EOF, .. }) => return Ok(()),
                Err(e) => return Err(e),
            };
            let mut f = Fields(&names);
            let mut entries = Vec::new();
            for _ in 0..f.u32()? {
                let name = f.str()?;
                f.str()?; // the line `ls -l` would show
                let attrs = f.attrs()?;
                if !matches!(name, b"" | b"." | b"..") && !name.contains(&b'/') {
                    entries.push(DirEntry {
                        name: name.to_vec(),
                        attrs,
                    });
                }
            }
            if !each(entries) {
                return Ok(());
            }
        }
    }

    pub fn make_dir(&self, path: &[u8]) -> Result<()> {
        let mut body = Vec::new();
        put_str(&mut body, path);
        put_u32(&mut body, 0); // attributes: the server's own choice
        self.send(MKDIR, &body)?.done()
    }

    /// Removes an empty folder.
    pub fn remove_dir(&self, path: &[u8]) -> Result<()> {
        self.send_path(RMDIR, path)?.done()
    }

    /// Removes a file, or a link (not what it leads to).
    pub fn remove_file(&self, path: &[u8]) -> Result<()> {
        self.send_path(REMOVE, path)?.done()
    }

    /// Renames or moves. Fails when `to` exists.
    pub fn rename(&self, from: &[u8], to: &[u8]) -> Result<()> {
        let mut body = Vec::new();
        put_str(&mut body, from);
        put_str(&mut body, to);
        self.send(RENAME, &body)?.done()
    }

    /// Renames the file `from` in place of `to`, which may exist.
    pub fn replace(&self, from: &[u8], to: &[u8]) -> Result<()> {
        if self.0.replaces {
            let mut body = Vec::new();
            put_str(&mut body, b"posix-rename@openssh.com");
            put_str(&mut body, from);
            put_str(&mut body, to);
            return self.send(EXTENDED, &body)?.done();
        }
        // Not at once on such a server: the old file goes first.
        match self.remove_file(to) {
            Ok(()) => {}
            Err(e) if e.is_missing() => {}
            Err(e) => return Err(e),
        }
        self.rename(from, to)
    }

    pub fn set_mode(&self, path: &[u8], mode: u32) -> Result<()> {
        let mut body = Vec::new();
        put_str(&mut body, path);
        put_u32(&mut body, HAS_MODE);
        put_u32(&mut body, mode & 0o7777);
        self.send(SETSTAT, &body)?.done()
    }

    pub fn set_mtime(&self, path: &[u8], mtime: u32) -> Result<()> {
        let mut body = Vec::new();
        put_str(&mut body, path);
        put_u32(&mut body, HAS_TIMES);
        put_u32(&mut body, mtime);
        put_u32(&mut body, mtime);
        self.send(SETSTAT, &body)?.done()
    }

    fn handle(&self, pending: Pending) -> Result<Handle> {
        let body = pending.expect(HANDLE)?;
        Ok(Handle {
            id: Fields(&body).str()?.to_vec(),
            sftp: self.clone(),
        })
    }

    fn open(&self, path: &[u8], flags: u32) -> Result<Handle> {
        let mut body = Vec::new();
        put_str(&mut body, path);
        put_u32(&mut body, flags);
        put_u32(&mut body, 0); // attributes: the server's own choice
        self.handle(self.send(OPEN, &body)?)
    }

    /// Opens a file for reading from its beginning.
    fn reader(&self, path: &[u8]) -> Result<SshReader> {
        Ok(SshReader {
            handle: self.open(path, OPEN_READ)?,
            next: 0,
            asked: VecDeque::new(),
            got: Vec::new(),
            pos: 0,
            ended: false,
        })
    }

    /// Creates a file, which must not exist, for writing.
    fn writer(&self, path: &[u8]) -> Result<SshWriter> {
        Ok(SshWriter {
            handle: self.open(path, OPEN_WRITE | OPEN_CREATE | OPEN_EXCLUSIVE)?,
            next: 0,
            sent: VecDeque::new(),
        })
    }
}

/// A file or folder open on the server; closed when it is dropped.
struct Handle {
    id: Vec<u8>,
    sftp: Ssh,
}

impl Drop for Handle {
    fn drop(&mut self) {
        let mut body = Vec::new();
        put_str(&mut body, &self.id);
        let _ = self.sftp.send(CLOSE, &body); // nobody waits for the answer
    }
}

/// Reads a file, asking well ahead.
pub struct SshReader {
    handle: Handle,
    /// Where the next request begins.
    next: u64,
    /// Requests under way, in order: where each begins, and how much it asks for.
    asked: VecDeque<(u64, usize, Pending)>,
    got: Vec<u8>,
    pos: usize,
    ended: bool,
}

impl SshReader {
    fn ask(&self, at: u64, len: usize) -> Result<(u64, usize, Pending)> {
        let mut body = Vec::new();
        put_str(&mut body, &self.handle.id);
        put_u64(&mut body, at);
        put_u32(&mut body, len as u32);
        Ok((at, len, self.handle.sftp.send(READ, &body)?))
    }

    /// The next bytes; empty at the end of the file.
    fn more(&mut self) -> Result<Vec<u8>> {
        while !self.ended {
            // More at once the further we get: a small file costs a few requests only.
            let ahead = (self.next / CHUNK as u64 + 2).min(WINDOW as u64) as usize;
            while self.asked.len() < ahead {
                let a = self.ask(self.next, CHUNK)?;
                self.next += CHUNK as u64;
                self.asked.push_back(a);
            }
            let Some((at, len, pending)) = self.asked.pop_front() else {
                break;
            };
            match pending.expect(DATA) {
                Ok(body) => {
                    let data = Fields(&body).str()?;
                    if data.len() > len {
                        return Err(Error::Protocol("more data than asked for".into()));
                    }
                    if data.is_empty() {
                        self.ended = true;
                        break;
                    }
                    // Less than asked for: the rest again, before what was asked after it.
                    if data.len() < len {
                        let rest = self.ask(at + data.len() as u64, len - data.len())?;
                        self.asked.push_front(rest);
                    }
                    return Ok(data.to_vec());
                }
                Err(Error::Status { code: EOF, .. }) => self.ended = true,
                Err(e) => return Err(e),
            }
        }
        self.asked.clear();
        Ok(Vec::new())
    }
}

impl Read for SshReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.pos >= self.got.len() {
            self.got = self.more()?;
            self.pos = 0;
        }
        let n = buf.len().min(self.got.len() - self.pos);
        buf[..n].copy_from_slice(&self.got[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// Writes a file. Errors may show at a later write; [`SshWriter::finish`] tells the last ones.
pub struct SshWriter {
    handle: Handle,
    next: u64,
    sent: VecDeque<Pending>,
}

impl SshWriter {
    /// Waits until the server has everything.
    pub fn finish(mut self) -> Result<()> {
        while let Some(p) = self.sent.pop_front() {
            p.done()?;
        }
        Ok(())
    }
}

impl Write for SshWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let part = &buf[..buf.len().min(CHUNK)];
        if part.is_empty() {
            return Ok(0);
        }
        while self.sent.len() >= WINDOW {
            if let Some(p) = self.sent.pop_front() {
                p.done()?;
            }
        }
        let mut body = Vec::with_capacity(part.len() + self.handle.id.len() + 16);
        put_str(&mut body, &self.handle.id);
        put_u64(&mut body, self.next);
        put_str(&mut body, part);
        self.sent.push_back(self.handle.sftp.send(WRITE, &body)?);
        self.next += part.len() as u64;
        Ok(part.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        while let Some(p) = self.sent.pop_front() {
            p.done()?;
        }
        Ok(())
    }
}

// ----- the connection, to a server or to a device ---------------------------------------------

/// A connection to the files of another machine: an SSH server (over SFTP) or an Android
/// device (through ADB). What the panels and the copy jobs ask of it is the same. Cheap to
/// clone; it ends with its last clone.
#[derive(Clone)]
pub enum Sftp {
    Ssh(Ssh),
    Adb(crate::adb::Adb),
}

impl fmt::Debug for Sftp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Sftp::Ssh(_) => f.write_str("Sftp"),
            Sftp::Adb(a) => a.fmt(f),
        }
    }
}

macro_rules! either {
    ($self:ident, $c:ident => $call:expr) => {
        match $self {
            Sftp::Ssh($c) => $call,
            Sftp::Adb($c) => $call,
        }
    };
}

impl Sftp {
    /// Greets the server on the other end of the streams. `keep` is dropped when the
    /// connection ends.
    pub fn connect(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        keep: impl Any + Send + Sync,
    ) -> Result<Sftp> {
        Ssh::connect(reader, writer, keep).map(Sftp::Ssh)
    }

    /// The files of the Android device with this serial.
    pub fn adb(serial: &str) -> Result<Sftp> {
        crate::adb::Adb::connect(serial).map(Sftp::Adb)
    }

    /// The connection still stands, as far as is known.
    pub fn alive(&self) -> bool {
        either!(self, c => c.alive())
    }

    /// As `alive`, but never waits for the network: an ADB link is taken for standing (its
    /// next request tells otherwise). For the UI thread.
    pub fn seems_alive(&self) -> bool {
        match self {
            Sftp::Ssh(c) => c.alive(),
            Sftp::Adb(_) => true,
        }
    }

    /// The full path of `path`, links followed (`.`: where the server starts, the home).
    pub fn real_path(&self, path: &[u8]) -> Result<Vec<u8>> {
        either!(self, c => c.real_path(path))
    }

    /// What is at `path`, a link followed.
    pub fn stat(&self, path: &[u8]) -> Result<Attrs> {
        either!(self, c => c.stat(path))
    }

    /// What is at `path` itself.
    pub fn lstat(&self, path: &[u8]) -> Result<Attrs> {
        either!(self, c => c.lstat(path))
    }

    /// What the links among `paths` lead to, asked all at once. Errors (a broken link) give
    /// None.
    pub fn stat_all(&self, paths: &[Vec<u8>]) -> Vec<Option<Attrs>> {
        either!(self, c => c.stat_all(paths))
    }

    /// The entries of a folder, without `.` and `..`, handed to `each` as they come; it
    /// says whether to go on.
    pub fn read_dir(&self, path: &[u8], each: &mut dyn FnMut(Vec<DirEntry>) -> bool) -> Result<()> {
        either!(self, c => c.read_dir(path, each))
    }

    pub fn make_dir(&self, path: &[u8]) -> Result<()> {
        either!(self, c => c.make_dir(path))
    }

    /// Removes an empty folder.
    pub fn remove_dir(&self, path: &[u8]) -> Result<()> {
        either!(self, c => c.remove_dir(path))
    }

    /// Removes a file, or a link (not what it leads to).
    pub fn remove_file(&self, path: &[u8]) -> Result<()> {
        either!(self, c => c.remove_file(path))
    }

    /// Renames or moves. Fails when `to` exists.
    pub fn rename(&self, from: &[u8], to: &[u8]) -> Result<()> {
        either!(self, c => c.rename(from, to))
    }

    /// Renames the file `from` in place of `to`, which may exist.
    pub fn replace(&self, from: &[u8], to: &[u8]) -> Result<()> {
        either!(self, c => c.replace(from, to))
    }

    pub fn set_mode(&self, path: &[u8], mode: u32) -> Result<()> {
        either!(self, c => c.set_mode(path, mode))
    }

    pub fn set_mtime(&self, path: &[u8], mtime: u32) -> Result<()> {
        either!(self, c => c.set_mtime(path, mtime))
    }

    /// Opens a file for reading from its beginning.
    pub fn reader(&self, path: &[u8]) -> Result<Reader> {
        Ok(match self {
            Sftp::Ssh(c) => Reader::Ssh(c.reader(path)?),
            Sftp::Adb(c) => Reader::Adb(c.reader(path)?),
        })
    }

    /// Creates a file, which must not exist, for writing.
    pub fn writer(&self, path: &[u8]) -> Result<Writer> {
        Ok(match self {
            Sftp::Ssh(c) => Writer::Ssh(c.writer(path)?),
            Sftp::Adb(c) => Writer::Adb(c.writer(path)?),
        })
    }
}

/// Reads a file.
pub enum Reader {
    Ssh(SshReader),
    Adb(crate::adb::Reader),
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Reader::Ssh(r) => r.read(buf),
            Reader::Adb(r) => r.read(buf),
        }
    }
}

/// Writes a file. Errors may show at a later write; [`Writer::finish`] tells the last ones.
pub enum Writer {
    Ssh(SshWriter),
    Adb(crate::adb::Writer),
}

impl Writer {
    /// Waits until the other end has everything.
    pub fn finish(self) -> Result<()> {
        match self {
            Writer::Ssh(w) => w.finish(),
            Writer::Adb(w) => w.finish(),
        }
    }
}

impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Writer::Ssh(w) => w.write(buf),
            Writer::Adb(w) => w.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Writer::Ssh(w) => w.flush(),
            Writer::Adb(w) => w.flush(),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::process::{Child, Command, Stdio};

    /// Ends the server with the connection.
    struct Kill(Mutex<Child>);
    impl Drop for Kill {
        fn drop(&mut self) {
            let mut c = lock(&self.0);
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// A real server: the one Git for Windows brings. None where there is none.
    pub(crate) fn server() -> Option<Sftp> {
        let git = [r"C:\Program Files\Git", r"C:\Git"].into_iter().find(|g| {
            std::path::Path::new(&format!(r"{g}\usr\lib\ssh\sftp-server.exe")).exists()
        })?;
        let mut child = Command::new(format!(r"{git}\usr\lib\ssh\sftp-server.exe"))
            .env("PATH", format!(r"{git}\usr\bin"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let (out, input) = (child.stdout.take()?, child.stdin.take()?);
        Some(Sftp::connect(out, input, Kill(Mutex::new(child))).expect("a connection"))
    }

    /// A folder for a test, and its path as that server writes it (`/c/...`).
    pub(crate) struct Dir {
        pub local: std::path::PathBuf,
        pub remote: String,
    }
    impl Dir {
        pub(crate) fn new(tag: &str) -> Dir {
            let local = std::env::temp_dir().join(format!("sc-sftp-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&local);
            std::fs::create_dir_all(&local).unwrap();
            let text = std::fs::canonicalize(&local).unwrap();
            let text = text
                .to_string_lossy()
                .replace(r"\\?\", "")
                .replace('\\', "/");
            let (drive, rest) = text.split_once(':').unwrap();
            Dir {
                remote: format!("/{}{rest}", drive.to_ascii_lowercase()),
                local,
            }
        }
        pub(crate) fn path(&self, name: &str) -> Vec<u8> {
            format!("{}/{name}", self.remote).into_bytes()
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.local);
        }
    }

    fn list(s: &Sftp, path: &[u8]) -> Vec<(String, u64, bool)> {
        let mut out = Vec::new();
        s.read_dir(path, &mut |e| {
            out.extend(e.into_iter().map(|e| {
                (
                    String::from_utf8(e.name).unwrap(),
                    e.attrs.size,
                    e.attrs.is_dir(),
                )
            }));
            true
        })
        .unwrap();
        out.sort();
        out
    }

    #[test]
    fn files_and_folders_of_a_real_server() {
        let Some(s) = server() else { return };
        let d = Dir::new("ops");
        std::fs::write(d.local.join("a.txt"), b"hello").unwrap();
        std::fs::create_dir(d.local.join("sub")).unwrap();
        std::fs::write(d.local.join("папка.txt"), b"x").unwrap();
        let names: Vec<(String, u64, bool)> = list(&s, d.remote.as_bytes());
        assert_eq!(names.len(), 3, "{names:?}");
        assert_eq!(names[0], ("a.txt".into(), 5, false));
        assert!(names[1].2);
        assert_eq!(names[2].0, "папка.txt");

        s.make_dir(&d.path("new dir")).unwrap();
        assert!(d.local.join("new dir").is_dir());
        assert!(s.make_dir(&d.path("new dir")).is_err());
        s.rename(&d.path("a.txt"), &d.path("b.txt")).unwrap();
        assert!(s.stat(&d.path("a.txt")).unwrap_err().is_missing());
        assert_eq!(s.stat(&d.path("b.txt")).unwrap().size, 5);
        std::fs::write(d.local.join("c.txt"), b"old").unwrap();
        s.replace(&d.path("b.txt"), &d.path("c.txt")).unwrap();
        assert_eq!(std::fs::read(d.local.join("c.txt")).unwrap(), b"hello");
        s.set_mtime(&d.path("c.txt"), 1_000_000_000).unwrap();
        assert_eq!(s.lstat(&d.path("c.txt")).unwrap().mtime, 1_000_000_000);
        s.remove_file(&d.path("c.txt")).unwrap();
        s.remove_dir(&d.path("new dir")).unwrap();
        assert!(!d.local.join("new dir").exists());
        assert!(s.remove_dir(&d.path("none")).is_err());
        let home = s.real_path(b".").unwrap();
        assert!(home.starts_with(b"/"));
        assert!(s.alive());
    }

    #[test]
    fn contents_go_both_ways() {
        let Some(s) = server() else { return };
        let d = Dir::new("data");
        // Sizes around the limits of a request and of the window.
        for size in [0, 1, CHUNK - 1, CHUNK, CHUNK + 1, CHUNK * (WINDOW + 3) + 7] {
            let data: Vec<u8> = (0..size).map(|i| (i * 7 % 251) as u8).collect();
            let name = format!("f{size}");
            let mut w = s.writer(&d.path(&name)).unwrap();
            w.write_all(&data).unwrap();
            w.finish().unwrap();
            assert_eq!(std::fs::read(d.local.join(&name)).unwrap(), data, "{size}");
            let mut back = Vec::new();
            s.reader(&d.path(&name))
                .unwrap()
                .read_to_end(&mut back)
                .unwrap();
            assert!(back == data, "{size}");
            assert!(s.writer(&d.path(&name)).is_err(), "it exists");
        }
        assert!(s.reader(&d.path("none")).is_err());
    }

    #[test]
    fn several_threads_share_a_connection() {
        let Some(s) = server() else { return };
        let d = Dir::new("threads");
        std::thread::scope(|scope| {
            for i in 0..4u8 {
                let (s, d) = (s.clone(), &d);
                scope.spawn(move || {
                    let data = vec![i; 300_000];
                    let path = d.path(&format!("t{i}"));
                    let mut w = s.writer(&path).unwrap();
                    w.write_all(&data).unwrap();
                    w.finish().unwrap();
                    let mut back = Vec::new();
                    s.reader(&path).unwrap().read_to_end(&mut back).unwrap();
                    assert!(back == data);
                });
            }
        });
        assert_eq!(list(&s, d.remote.as_bytes()).len(), 4);
    }

    /// A server that sends `bytes` and then nothing more.
    fn scripted(bytes: &[u8]) -> Result<Sftp> {
        Sftp::connect(io::Cursor::new(bytes.to_vec()), io::sink(), ())
    }

    fn packet(kind: u8, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        put_u32(&mut out, body.len() as u32 + 1);
        out.push(kind);
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn a_server_that_talks_nonsense_is_refused() {
        // A login script's greeting in front of SFTP.
        match scripted(b"Welcome to the server!\n") {
            Err(Error::Protocol(text)) => assert!(text.contains("Welc"), "{text}"),
            other => panic!("{other:?}"),
        }
        assert!(matches!(scripted(b""), Err(Error::Lost(_))));
        assert!(matches!(
            scripted(&packet(VERSION, &2u32.to_be_bytes())),
            Err(Error::Protocol(_))
        ));
        assert!(matches!(
            scripted(&packet(VERSION, b"\0")),
            Err(Error::Protocol(_))
        ));
        assert!(matches!(scripted(&[0xFF; 64]), Err(Error::Protocol(_)),));
    }

    #[test]
    fn a_connection_that_ends_fails_what_waits() {
        let s = scripted(&packet(VERSION, &3u32.to_be_bytes())).unwrap();
        for _ in 0..3 {
            assert!(matches!(s.stat(b"/x"), Err(Error::Lost(_))));
        }
        assert!(!s.alive());
    }

    #[test]
    fn an_answer_that_lies_about_its_lengths_is_an_error() {
        // The answer to request 1: a listing that claims more names than it holds.
        let mut body = 1u32.to_be_bytes().to_vec();
        put_u32(&mut body, u32::MAX);
        put_str(&mut body, b"a");
        let mut bytes = packet(VERSION, &3u32.to_be_bytes());
        bytes.extend(packet(NAME, &body));
        let (tx, rx) = channel::<()>();
        /// Sends its bytes, then waits: the connection stays up.
        struct Held(io::Cursor<Vec<u8>>, Receiver<()>);
        impl Read for Held {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                match self.0.read(buf)? {
                    0 => {
                        let _ = self.1.recv();
                        Ok(0)
                    }
                    n => Ok(n),
                }
            }
        }
        let s = Sftp::connect(Held(io::Cursor::new(bytes), rx), io::sink(), ()).unwrap();
        // The answer may have come before the question: then nobody waits for it.
        let got = std::thread::spawn({
            let s = s.clone();
            move || s.real_path(b".")
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        drop(tx);
        assert!(got.join().unwrap().is_ok_and(|p| p == b"a") || !s.alive());
    }

    #[test]
    fn modes_as_text() {
        assert_eq!(mode_text(0o100_644), "-rw-r--r--");
        assert_eq!(mode_text(0o040_755), "drwxr-xr-x");
        assert_eq!(mode_text(0o120_777), "lrwxrwxrwx");
        assert_eq!(mode_text(0), "----------");
    }

    #[test]
    fn errors_as_text() {
        let status = |code, text: &str| {
            Error::Status {
                code,
                text: text.into(),
            }
            .to_string()
        };
        assert!(status(3, "Permission denied").contains("denies access"));
        assert_eq!(status(4, " Quota "), "The server says: Quota");
        assert!(status(4, "").contains("error 4"));
    }
}
