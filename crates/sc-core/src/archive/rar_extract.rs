//! Extracting RAR members: plain members of a non-solid archive are read directly; solid
//! archives and volume sets need an ordered pass, which `rars` drives by pushing bytes into
//! writers, while our engine pulls from a `Read`. The bridge runs the pass on its own
//! thread and hands the bytes over a bounded channel.

use super::extract::{ArchiveHr, write_entry};
use super::index::{ArchiveIndex, IndexEntry};
use super::rar_reader::{RarSet, map_err_for, read_options};
use super::{E_DAMAGED, Password};
use crate::copy::file::{Control, Counters, E_ABORTED};
use crate::path::WPath;
use std::cell::Cell;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::time::Duration;

/// Bytes per message from the pass thread, and how many messages may wait.
const CHUNK: usize = 256 << 10;
const QUEUE: usize = 4;

/// Extracts member `i` of a RAR archive to `dst` (see `extract::extract_entry_with`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn extract_member(
    index: &ArchiveIndex,
    i: usize,
    entry: &IndexEntry,
    archive: &WPath,
    dst: &WPath,
    ctl: &Control,
    counters: &Counters,
    zips: &super::extract::ZipPool,
    password: Option<&Password>,
) -> Result<(), i32> {
    let set = &zips.rar_set(archive, password, &ctl.cancel)?;
    if !index.solid && set.archives.len() == 1 {
        if entry.entry.size == 0 {
            return write_entry(&mut std::io::empty(), entry, archive, dst, ctl, counters);
        }
        let reader = set.archives[0]
            .open_member(i, read_options(password))
            .map_err(|e| map_err_for(&e, set, entry.encrypted))?;
        let mut r = MemberRead {
            inner: reader,
            set: set.clone(),
            encrypted: entry.encrypted,
        };
        // Dropping the reader stops its decoder thread.
        return write_entry(&mut r, entry, archive, dst, ctl, counters);
    }
    let mut result = Err(E_DAMAGED);
    rar_pass(
        set,
        index.solid,
        &|k| (k == i).then_some(0),
        &|| ctl.is_cancelled(),
        &|| ctl.is_paused(),
        password,
        &mut |_, r| {
            result = write_entry(r, entry, archive, dst, ctl, counters);
            Ok(false)
        },
    )?;
    if ctl.is_cancelled() {
        return Err(E_ABORTED);
    }
    result
}

/// A member read straight from a non-solid archive, with `rars` errors turned into ours.
struct MemberRead {
    inner: rars::MemberReader,
    set: Arc<RarSet>,
    encrypted: bool,
}

impl Read for MemberRead {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf).map_err(|e| {
            let hr = e
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<rars::Error>())
                .map_or(E_DAMAGED, |re| map_err_for(re, &self.set, self.encrypted));
            std::io::Error::other(ArchiveHr(hr))
        })
    }
}

/// What the pass thread sends: a wanted member begins, its bytes, its end (verified, or
/// failed with an HRESULT).
enum Msg {
    Start(usize),
    Data(Vec<u8>),
    End(Result<(), i32>),
}

/// The writer `rars` decodes a wanted member into: bytes go over the channel; `flush`
/// (called only once the member is verified) ends it.
struct ChannelWriter {
    tx: SyncSender<Msg>,
    buf: Vec<u8>,
    open: Rc<Cell<bool>>,
}

impl ChannelWriter {
    fn send(&self, msg: Msg) -> std::io::Result<()> {
        self.tx
            .send(msg)
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::BrokenPipe))
    }
}

impl Write for ChannelWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        if self.buf.len() >= CHUNK {
            let full = std::mem::replace(&mut self.buf, Vec::with_capacity(CHUNK));
            self.send(Msg::Data(full))?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if !self.buf.is_empty() {
            let rest = std::mem::take(&mut self.buf);
            self.send(Msg::Data(rest))?;
        }
        self.open.set(false);
        self.send(Msg::End(Ok(())))
    }
}

/// Where data nobody wants goes (solid data before a wanted file): dropped, but held while
/// the job is paused so pausing stops the decoding too.
struct PauseSink {
    paused: Arc<std::sync::atomic::AtomicBool>,
    token: rars::ReadCancellation,
}

impl Write for PauseSink {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        while self.paused.load(std::sync::atomic::Ordering::Relaxed) && !self.token.is_cancelled() {
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The consumer side of one member: reads the bytes the pass sends until its end.
struct PassRead<'a> {
    rx: &'a Receiver<Msg>,
    pending: Vec<u8>,
    at: usize,
    ended: bool,
}

impl PassRead<'_> {
    /// Reads and drops what is left of the member (the consumer did not want it all).
    fn finish(&mut self) {
        let mut sink = [0u8; 8192];
        while !self.ended {
            if self.read(&mut sink).is_err() {
                break;
            }
        }
    }
}

impl Read for PassRead<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if self.at < self.pending.len() {
                let n = buf.len().min(self.pending.len() - self.at);
                buf[..n].copy_from_slice(&self.pending[self.at..self.at + n]);
                self.at += n;
                return Ok(n);
            }
            if self.ended {
                return Ok(0);
            }
            match self.rx.recv() {
                Ok(Msg::Data(d)) => {
                    self.pending = d;
                    self.at = 0;
                }
                Ok(Msg::End(Ok(()))) => {
                    self.ended = true;
                    return Ok(0);
                }
                Ok(Msg::End(Err(hr))) => {
                    self.ended = true;
                    return Err(std::io::Error::other(ArchiveHr(hr)));
                }
                Ok(Msg::Start(_)) | Err(_) => {
                    self.ended = true;
                    return Err(std::io::Error::other(ArchiveHr(E_DAMAGED)));
                }
            }
        }
    }
}

/// One ordered pass over a RAR archive or volume set: `wanted` picks members by index
/// (`Locator::Rar`) and gives each an item number for `f`; `f` gets the member's verified
/// bytes as a `Read` and returns false to stop. The pass stops after the last wanted
/// member, when `f` says so, or when `stop` turns true; nothing is left running.
pub(crate) fn rar_pass(
    set: &Arc<RarSet>,
    solid: bool,
    wanted: &dyn Fn(usize) -> Option<usize>,
    stop: &dyn Fn() -> bool,
    pause: &dyn Fn() -> bool,
    password: Option<&Password>,
    f: &mut dyn FnMut(usize, &mut dyn Read) -> Result<bool, i32>,
) -> Result<(), i32> {
    let items: Vec<Option<usize>> = (0..set.names.len()).map(wanted).collect();
    if items.iter().all(Option::is_none) {
        return Ok(());
    }
    let token = rars::ReadCancellation::new();
    // Pause as seen here, for the pass thread: it holds data nobody wants (solid data
    // before a wanted file) while it is set; wanted data waits on the channel anyway.
    let paused = Arc::new(std::sync::atomic::AtomicBool::new(pause()));
    let (tx, rx) = sync_channel::<Msg>(QUEUE);
    let producer = {
        let set = set.clone();
        let token = token.clone();
        let password = password.cloned();
        let paused = paused.clone();
        std::thread::Builder::new()
            .name("sc-rar-pass".into())
            .spawn(move || produce(&set, &items, solid, password.as_ref(), &token, &paused, tx))
            .map_err(|_| E_DAMAGED)?
    };
    let note_pause = || paused.store(pause(), std::sync::atomic::Ordering::Relaxed);
    let mut consumer_result = Ok(());
    let mut stopped = false;
    loop {
        let msg = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(m) => m,
            Err(RecvTimeoutError::Timeout) => {
                note_pause();
                if stop() {
                    stopped = true;
                    break;
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        note_pause();
        let Msg::Start(item) = msg else {
            continue;
        };
        if stop() {
            stopped = true;
            break;
        }
        let mut r = PassRead {
            rx: &rx,
            pending: Vec::new(),
            at: 0,
            ended: false,
        };
        let go = f(item, &mut r);
        match go {
            Ok(true) => r.finish(),
            Ok(false) => {
                stopped = true;
                break;
            }
            Err(hr) => {
                consumer_result = Err(hr);
                stopped = true;
                break;
            }
        }
    }
    if stopped {
        token.cancel();
    }
    // Unblocks a pass waiting to send, then waits for it: no thread or handle outlives us.
    drop(rx);
    let produced = producer.join().unwrap_or(Err(E_DAMAGED));
    consumer_result?;
    if stopped { Ok(()) } else { produced }
}

/// The pass thread: decodes in archive order, wanted members into channel writers,
/// unwanted solid data into a sink, and stops after the last wanted member.
fn produce(
    set: &RarSet,
    items: &[Option<usize>],
    solid: bool,
    password: Option<&Password>,
    token: &rars::ReadCancellation,
    paused: &Arc<std::sync::atomic::AtomicBool>,
    tx: SyncSender<Msg>,
) -> Result<(), i32> {
    let sink = || -> Box<dyn Write> {
        Box::new(PauseSink {
            paused: paused.clone(),
            token: token.clone(),
        })
    };
    let last_wanted = items.iter().rposition(Option::is_some).unwrap_or(0);
    let open = Rc::new(Cell::new(false));
    let delivered_all = Cell::new(false);
    // The member being decoded, for reading its errors.
    let current = Cell::new(0usize);
    let writer = |item: usize| -> rars::Result<Box<dyn Write>> {
        tx.send(Msg::Start(item))
            .map_err(|_| rars::Error::Cancelled)?;
        open.set(true);
        Ok(Box::new(ChannelWriter {
            tx: tx.clone(),
            buf: Vec::with_capacity(CHUNK),
            open: open.clone(),
        }))
    };
    let opts = read_options(password).with_cancellation(token);
    let result = if set.archives.len() == 1 {
        let mut k = 0usize;
        set.archives[0]
            .extract_with_control(opts, |m| {
                let i = k;
                k += 1;
                current.set(i);
                if i > last_wanted {
                    delivered_all.set(true);
                    return Ok(rars::ExtractionDecision::Stop);
                }
                match items.get(i).copied().flatten() {
                    Some(item) if m.meta.has_payload() => {
                        Ok(rars::ExtractionDecision::Extract(writer(item)?))
                    }
                    Some(item) => {
                        // Nothing stored (an empty file): it ends at once.
                        tx.send(Msg::Start(item))
                            .map_err(|_| rars::Error::Cancelled)?;
                        tx.send(Msg::End(Ok(())))
                            .map_err(|_| rars::Error::Cancelled)?;
                        Ok(rars::ExtractionDecision::Skip)
                    }
                    None if solid && m.meta.has_payload() => {
                        Ok(rars::ExtractionDecision::Extract(sink()))
                    }
                    None => Ok(rars::ExtractionDecision::Skip),
                }
            })
            .map(|_| ())
    } else {
        // Members of a set are matched by stored name and occurrence.
        let mut by_name: HashMap<(&[u8], usize), usize> = HashMap::new();
        let mut seen: HashMap<&[u8], usize> = HashMap::new();
        for (i, n) in set.names.iter().enumerate() {
            let c = seen.entry(n).or_insert(0);
            by_name.insert((n, *c), i);
            *c += 1;
        }
        let mut seen: HashMap<Vec<u8>, usize> = HashMap::new();
        rars::extract_volumes_to_with_options(&set.archives, opts, |meta| {
            let c = seen.entry(meta.name.clone()).or_insert(0);
            let k = by_name.get(&(&meta.name[..], *c)).copied();
            *c += 1;
            if let Some(i) = k {
                current.set(i);
            }
            match k {
                Some(i) if i > last_wanted => {
                    delivered_all.set(true);
                    Err(rars::Error::Cancelled)
                }
                Some(i) => match items.get(i).copied().flatten() {
                    Some(item) => writer(item),
                    None => Ok(sink()),
                },
                None => Ok(sink()),
            }
        })
    };
    match result {
        Ok(()) => Ok(()),
        Err(e) if delivered_all.get() && e.kind() == rars::ErrorKind::Cancelled => Ok(()),
        Err(e) => {
            let encrypted = set.encrypted.get(current.get()).copied().unwrap_or(false);
            let hr = map_err_for(&e, set, encrypted);
            if open.get() {
                let _ = tx.send(Msg::End(Err(hr)));
            }
            Err(hr)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::index::tests::{TempDir, w, wpath};
    use crate::archive::tests::rar_fixture;
    use crate::archive::{
        E_PASSWORD_REQUIRED, E_VOLUME_MISSING, E_WRONG_PASSWORD, E_WRONG_PASSWORD_OR_DAMAGED,
        Password, build_index,
    };
    use crate::copy::file::{Control, Counters, E_ABORTED};
    use std::sync::atomic::AtomicBool;

    fn crc(data: &[u8]) -> u32 {
        let mut c = flate2::Crc::new();
        c.update(data);
        c.sum()
    }

    fn index(p: &std::path::Path, pw: Option<&Password>) -> crate::archive::ArchiveIndex {
        build_index(&wpath(p), pw, &AtomicBool::new(false)).unwrap()
    }

    fn extract(
        archive: &std::path::Path,
        inner: &str,
        dst: &std::path::Path,
        pw: Option<&str>,
    ) -> Result<Vec<u8>, i32> {
        let pw = pw.map(Password::new);
        let ix = index(archive, None);
        crate::archive::extract::extract_entry_with(
            &wpath(archive),
            &ix,
            &w(inner),
            &wpath(dst),
            &Control::default(),
            &Counters::default(),
            &crate::archive::extract::ZipPool::default(),
            pw.as_ref(),
        )?;
        Ok(std::fs::read(dst).unwrap())
    }

    fn copies(tag: &str, names: &[&str]) -> TempDir {
        let t = TempDir::new(tag);
        for n in names {
            std::fs::copy(rar_fixture(n), t.file(n)).unwrap();
        }
        t
    }

    const MULTIVOL: [&str; 3] = [
        "multivol.part1.rar",
        "multivol.part2.rar",
        "multivol.part3.rar",
    ];
    const ENC_MULTIVOL: [&str; 4] = [
        "encrypted_members_multivol.part1.rar",
        "encrypted_members_multivol.part2.rar",
        "encrypted_members_multivol.part3.rar",
        "encrypted_members_multivol.part4.rar",
    ];
    const SOLID_MULTIVOL: [&str; 6] = [
        "solid_multivol.part01.rar",
        "solid_multivol.part02.rar",
        "solid_multivol.part03.rar",
        "solid_multivol.part04.rar",
        "solid_multivol.part05.rar",
        "solid_multivol.part06.rar",
    ];

    #[test]
    fn extracts_plain_rar_members() {
        let t = TempDir::new("rx-plain");
        let data = extract(
            &rar_fixture("compressed_text_rar300.rar"),
            "text.txt",
            &t.file("text.txt"),
            None,
        )
        .unwrap();
        assert_eq!(crc(&data), 0x6a0d_746d);
        let ix = index(&rar_fixture("stored.rar"), None);
        for e in ix.list(&[]).unwrap() {
            let name = String::from_utf16_lossy(&e.entry.name);
            let data = extract(&rar_fixture("stored.rar"), &name, &t.file(&name), None).unwrap();
            assert_eq!(data.len() as u64, e.entry.size, "{name}");
        }
    }

    #[test]
    fn solid_pass_stops_after_last_wanted() {
        let t = copies("rx-solid", &SOLID_MULTIVOL);
        let p = t.file("solid_multivol.part01.rar");
        let ix = index(&p, None);
        let set = std::sync::Arc::new(
            crate::archive::rar_reader::open_listed(&wpath(&p), None, &AtomicBool::new(false))
                .unwrap()
                .0,
        );
        let want = match ix.get(&w("tiny.txt")).unwrap().locator {
            crate::archive::Locator::Rar(i) => i,
            l => panic!("{l:?}"),
        };
        let mut got = Vec::new();
        let started = std::time::Instant::now();
        rar_pass(
            &set,
            true,
            &|k| (k == want).then_some(7),
            &|| false,
            &|| false,
            None,
            &mut |item, r| {
                let mut v = Vec::new();
                r.read_to_end(&mut v).unwrap();
                got.push((item, v));
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(got, [(7, b"AAAAAAAA\n".to_vec())]);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn split_member_streams_across_volumes() {
        let t = copies("rx-split", &MULTIVOL);
        let data = extract(
            &t.file("multivol.part2.rar"),
            "random_4k.bin",
            &t.file("out.bin"),
            None,
        )
        .unwrap();
        assert_eq!(data.len(), 4096);
        // The whole solid set: the big file after the small one.
        let s = copies("rx-split-solid", &SOLID_MULTIVOL);
        let data = extract(
            &s.file("solid_multivol.part03.rar"),
            "bigtext_64k.bin",
            &s.file("big.bin"),
            None,
        )
        .unwrap();
        assert_eq!(crc(&data), 0xddc9_5682);
    }

    #[test]
    fn encrypted_members_need_password() {
        let t = copies("rx-enc", &ENC_MULTIVOL);
        let p = t.file("encrypted_members_multivol.part1.rar");
        assert_eq!(
            extract(&p, "m2.bin", &t.file("a.bin"), None).err(),
            Some(E_PASSWORD_REQUIRED)
        );
        assert!(!t.file("a.bin").exists());
        assert_eq!(
            extract(&p, "m2.bin", &t.file("b.bin"), Some("wrong")).err(),
            Some(E_WRONG_PASSWORD)
        );
        assert!(!t.file("b.bin").exists());
        let data = extract(&p, "m2.bin", &t.file("c.bin"), Some("password")).unwrap();
        assert_eq!(crc(&data), 0x9ac9_e626);
    }

    #[test]
    fn rar4_wrong_password_is_ambiguous() {
        let t = TempDir::new("rx-rar4pw");
        let p = rar_fixture("rar4_password.rar");
        assert_eq!(
            extract(&p, "file1.txt", &t.file("a.txt"), Some("wrong")).err(),
            Some(E_WRONG_PASSWORD_OR_DAMAGED)
        );
        assert!(!t.file("a.txt").exists());
        let data = extract(&p, "file1.txt", &t.file("b.txt"), Some("password")).unwrap();
        assert_eq!(data, b"file1\n");
    }

    #[test]
    fn volumes_are_released_after_extraction() {
        // A cached index must not keep the volumes open: on USB drives and shares an open
        // handle blocks deleting the folder and ejecting the drive.
        let t = copies("rx-release", &SOLID_MULTIVOL);
        let plain = TempDir::new("rx-release-plain");
        std::fs::copy(rar_fixture("stored.rar"), plain.file("stored.rar")).unwrap();
        let ix = index(&t.file("solid_multivol.part01.rar"), None);
        let pix = index(&plain.file("stored.rar"), None);
        let with = |archive: &std::path::Path,
                    ix: &crate::archive::ArchiveIndex,
                    inner: &str,
                    dst: &std::path::Path| {
            crate::archive::extract::extract_entry(
                &wpath(archive),
                ix,
                &w(inner),
                &wpath(dst),
                &Control::default(),
                &Counters::default(),
            )
            .unwrap();
        };
        with(
            &t.file("solid_multivol.part01.rar"),
            &ix,
            "tiny.txt",
            &plain.file("tiny.txt"),
        );
        let first = pix
            .list(&[])
            .unwrap()
            .iter()
            .find(|e| !e.entry.is_dir())
            .map(|e| String::from_utf16_lossy(&e.entry.name))
            .unwrap();
        with(
            &plain.file("stored.rar"),
            &pix,
            &first,
            &plain.file("out.bin"),
        );
        // Opening with no sharing fails while any other handle is open.
        let exclusive = |p: std::path::PathBuf| {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&p)
                .is_ok()
        };
        for n in SOLID_MULTIVOL {
            assert!(exclusive(t.file(n)), "{n} is still open");
        }
        assert!(
            exclusive(plain.file("stored.rar")),
            "stored.rar is still open"
        );
        drop((ix, pix));
    }

    /// A solid RAR: a large file nobody wants, then a small one that is wanted.
    fn solid_big_then_small(t: &TempDir) -> std::path::PathBuf {
        let mut b = rars::Builder::new(rars::ArchiveVersion::Rar50)
            .solid(true)
            .compression_level(Some(1));
        let mut x: u32 = 0x1234_5678;
        let big: Vec<u8> = (0..(8 << 20))
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                b"abcdefghij klmnop\n"[(x % 18) as usize]
            })
            .collect();
        b.add_bytes(b"big.txt".to_vec(), big, None, None).unwrap();
        b.add_bytes(b"small.txt".to_vec(), b"small\n".to_vec(), None, None)
            .unwrap();
        let p = t.file("bs.rar");
        b.write_to_path(&p, None).unwrap();
        p
    }

    #[test]
    fn pause_holds_the_solid_data_before_the_wanted_file() {
        let t = TempDir::new("rx-pause-solid");
        let p = solid_big_then_small(&t);
        let set = Arc::new(
            crate::archive::rar_reader::open_listed(&wpath(&p), None, &AtomicBool::new(false))
                .unwrap()
                .0,
        );
        let ctl = Control::default();
        ctl.pause();
        let started = AtomicBool::new(false);
        std::thread::scope(|s| {
            let h = s.spawn(|| {
                rar_pass(
                    &set,
                    true,
                    &|k| (k == 1).then_some(0),
                    &|| ctl.is_cancelled(),
                    &|| ctl.is_paused(),
                    None,
                    &mut |_, r| {
                        started.store(true, std::sync::atomic::Ordering::SeqCst);
                        let mut v = Vec::new();
                        r.read_to_end(&mut v).unwrap();
                        assert_eq!(v, b"small\n");
                        Ok(true)
                    },
                )
            });
            std::thread::sleep(std::time::Duration::from_secs(2));
            assert!(
                !started.load(std::sync::atomic::Ordering::SeqCst),
                "paused: the 8 MiB before the wanted file is not decoded meanwhile"
            );
            ctl.resume();
            assert_eq!(h.join().unwrap(), Ok(()));
        });
        assert!(started.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn esc_during_long_unwanted_solid_data_stops_the_pass() {
        let t = TempDir::new("rx-esc-solid");
        let p = solid_big_then_small(&t);
        let set = Arc::new(
            crate::archive::rar_reader::open_listed(&wpath(&p), None, &AtomicBool::new(false))
                .unwrap()
                .0,
        );
        let ctl = Control::default();
        let started = std::time::Instant::now();
        let mut called = false;
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(50));
                ctl.cancel(); // Esc while the 8 MiB nobody wants is being decoded
            });
            let r = rar_pass(
                &set,
                true,
                &|k| (k == 1).then_some(0),
                &|| ctl.is_cancelled(),
                &|| false,
                None,
                &mut |_, _| {
                    called = true;
                    Ok(true)
                },
            );
            assert_eq!(r, Ok(()));
        });
        assert!(!called, "the wanted file is not reached after Esc");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn esc_during_a_wanted_file_leaves_no_file() {
        let t = TempDir::new("rx-esc-member");
        let p = solid_big_then_small(&t);
        let ix = index(&p, None);
        let set = Arc::new(
            crate::archive::rar_reader::open_listed(&wpath(&p), None, &AtomicBool::new(false))
                .unwrap()
                .0,
        );
        let entry = ix.get(&w("big.txt")).unwrap();
        let ctl = Control::default();
        let dst = t.file("big.out");
        let mut result = Ok(());
        let started = std::time::Instant::now();
        rar_pass(
            &set,
            true,
            &|k| (k == 0).then_some(0),
            &|| ctl.is_cancelled(),
            &|| false,
            None,
            &mut |_, r| {
                let mut first = [0u8; 4096];
                r.read_exact(&mut first).unwrap();
                ctl.cancel(); // Esc while the wanted file is being written
                result = crate::archive::extract::write_entry(
                    r,
                    entry,
                    &wpath(&p),
                    &wpath(&dst),
                    &ctl,
                    &Counters::default(),
                );
                Ok(false)
            },
        )
        .unwrap();
        assert_eq!(result, Err(E_ABORTED));
        assert!(!dst.exists(), "the partial file is removed");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn zeroed_check_value_is_no_check() {
        // WinRAR 5.21 and older wrote an all-zero check value: only the checksum can tell,
        // and a wrong password must not read as plain damage.
        let t = TempDir::new("rx-zeroed");
        let p = rar_fixture("zeroed_password_check.rar");
        let ix = index(&p, None);
        let first = ix
            .list(&[])
            .unwrap()
            .iter()
            .find(|e| !e.entry.is_dir())
            .map(|e| String::from_utf16_lossy(&e.entry.name))
            .unwrap();
        assert_eq!(
            extract(&p, &first, &t.file("a"), Some("wrong")).err(),
            Some(E_WRONG_PASSWORD_OR_DAMAGED)
        );
        assert!(extract(&p, &first, &t.file("b"), Some("secret")).is_ok());
    }

    #[test]
    fn damage_after_a_verified_password_is_damage() {
        // Encrypted names prove the password once they decrypt: a bad member is damage,
        // not a wrong password (asking again would loop forever).
        let t = TempDir::new("rx-hdr-damage");
        let src = std::fs::read(rar_fixture("rar4_header_encrypted.rar")).unwrap();
        let pw = Password::new("password");
        let mut found = 0;
        for off in (20..src.len().saturating_sub(8)).rev() {
            let mut bytes = src.clone();
            bytes[off] ^= 0x55;
            let p = t.file(&format!("d{off}.rar"));
            std::fs::write(&p, &bytes).unwrap();
            let Ok(ix) = build_index(&wpath(&p), Some(&pw), &AtomicBool::new(false)) else {
                continue;
            };
            let r = crate::archive::extract::extract_entry_with(
                &wpath(&p),
                &ix,
                &w("file1.txt"),
                &wpath(&t.file(&format!("o{off}.txt"))),
                &Control::default(),
                &Counters::default(),
                &crate::archive::extract::ZipPool::default(),
                Some(&pw),
            );
            if let Err(hr) = r {
                assert_ne!(hr, E_WRONG_PASSWORD, "offset {off}");
                assert_ne!(hr, E_WRONG_PASSWORD_OR_DAMAGED, "offset {off}");
                found += 1;
                if found == 3 {
                    break;
                }
            }
        }
        assert!(found > 0, "some damage lists but fails to extract");
    }

    #[test]
    fn solid_set_without_its_first_volume_says_so() {
        // A solid set built here: five files, the later ones starting in later volumes.
        let t = TempDir::new("rx-solid-nofirst");
        let mut b = rars::Builder::new(rars::ArchiveVersion::Rar50)
            .solid(true)
            .volume_size(Some(8 << 10));
        let mut x: u32 = 0x9e37_79b9;
        for i in 0..5u8 {
            // Noise, so it does not compress into one volume.
            let data: Vec<u8> = (0..6000)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    x as u8
                })
                .collect();
            b.add_bytes(format!("f{i}.bin").into_bytes(), data, None, None)
                .unwrap();
        }
        let volumes = b.build_volumes(None).unwrap();
        assert!(volumes.len() >= 3, "{} volumes", volumes.len());
        for (k, v) in volumes.iter().enumerate().skip(1) {
            std::fs::write(t.file(&format!("s.part{}.rar", k + 1)), v).unwrap();
        }
        let p = t.file("s.part2.rar");
        let ix = index(&p, None);
        assert!(ix.missing_volume.is_some());
        // A file still listed either decodes (verified) or reports the missing first
        // volume; never "damaged".
        for e in ix.list(&[]).unwrap().iter().filter(|e| !e.entry.is_dir()) {
            let name = String::from_utf16_lossy(&e.entry.name);
            let r = extract(&p, &name, &t.file(&format!("o-{name}")), None);
            assert!(matches!(r, Ok(_) | Err(E_VOLUME_MISSING)), "{name}: {r:?}");
        }
    }

    #[test]
    fn missing_volume_member_reports_it() {
        let t = copies("rx-missing", &SOLID_MULTIVOL[..2]);
        assert_eq!(
            extract(
                &t.file("solid_multivol.part01.rar"),
                "bigtext_64k.bin",
                &t.file("big.bin"),
                None
            )
            .err(),
            Some(E_VOLUME_MISSING)
        );
    }

    #[test]
    fn cancel_mid_pass_cleans_up() {
        let t = copies("rx-cancel", &SOLID_MULTIVOL);
        let p = t.file("solid_multivol.part01.rar");
        let ix = index(&p, None);
        let ctl = Control::default();
        let dst = t.file("big.bin");
        let started = std::time::Instant::now();
        let r = {
            let counters = Counters::default();
            let entry = ix.get(&w("bigtext_64k.bin")).unwrap();
            let set = std::sync::Arc::new(
                crate::archive::rar_reader::open_listed(&wpath(&p), None, &AtomicBool::new(false))
                    .unwrap()
                    .0,
            );
            let want = match entry.locator {
                crate::archive::Locator::Rar(i) => i,
                l => panic!("{l:?}"),
            };
            ctl.cancel();
            let mut result = Ok(());
            rar_pass(
                &set,
                true,
                &|k| (k == want).then_some(0),
                &|| ctl.is_cancelled(),
                &|| false,
                None,
                &mut |_, r| {
                    result = crate::archive::extract::write_entry(
                        r,
                        entry,
                        &wpath(&p),
                        &wpath(&dst),
                        &ctl,
                        &counters,
                    );
                    Ok(false)
                },
            )
            .and(result)
        };
        assert!(matches!(r, Err(E_ABORTED) | Ok(())), "{r:?}");
        assert!(!dst.exists());
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        drop(ix);
        for n in SOLID_MULTIVOL {
            std::fs::remove_file(t.file(n)).expect("volumes are not held open");
        }
    }

    #[test]
    fn hard_link_and_copy_resolve() {
        let t = TempDir::new("rx-links");
        let p = rar_fixture("flat_links.rar");
        for n in ["b\\hard.txt", "b\\copy.txt"] {
            let dst = t.file(&n.replace('\\', "_"));
            assert_eq!(extract(&p, n, &dst, None).unwrap(), b"target\n", "{n}");
        }
        assert_eq!(
            extract(&p, "a\\sym.txt", &t.file("sym"), None).err(),
            Some(crate::archive::extract::E_LINK_NOT_COPIED)
        );
    }
}
