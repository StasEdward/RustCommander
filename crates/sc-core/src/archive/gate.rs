//! One reader/writer gate per archive: rewriting a zip waits for the reads and writes
//! running on it, and reads or writes started meanwhile wait for the rewrite, so nobody
//! sees the file replaced in the middle of their work. Keyed by the archive's set key
//! (every volume of a RAR set shares one gate).

use crate::path::WPath;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

#[derive(Default)]
struct State {
    readers: usize,
    writer: bool,
    writers_waiting: usize,
}

struct Gates {
    states: Mutex<HashMap<Vec<u16>, State>>,
    changed: Condvar,
}

fn gates() -> &'static Gates {
    static G: OnceLock<Gates> = OnceLock::new();
    G.get_or_init(|| Gates {
        states: Mutex::new(HashMap::new()),
        changed: Condvar::new(),
    })
}

fn key(archive: &WPath) -> Vec<u16> {
    super::set_key(archive)
        .to_string_lossy()
        .to_uppercase()
        .encode_utf16()
        .collect()
}

/// Waits until `ready` holds for the archive's state, then applies `take`; None when
/// `cancel` turns true first (anything noted while waiting is undone by `give_up`).
fn wait(
    k: &[u16],
    cancel: &AtomicBool,
    ready: impl Fn(&State) -> bool,
    take: impl FnOnce(&mut State),
    give_up: impl FnOnce(&mut State),
) -> bool {
    let g = gates();
    let mut states = g.states.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        let st = states.entry(k.to_vec()).or_default();
        if ready(st) {
            take(st);
            return true;
        }
        if cancel.load(Ordering::Relaxed) {
            give_up(st);
            g.changed.notify_all();
            return false;
        }
        states = g
            .changed
            .wait_timeout(states, Duration::from_millis(50))
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
}

fn release(k: &[u16], f: impl FnOnce(&mut State)) {
    let g = gates();
    let mut states = g.states.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(st) = states.get_mut(k) {
        f(st);
        if st.readers == 0 && !st.writer && st.writers_waiting == 0 {
            states.remove(k);
        }
    }
    g.changed.notify_all();
}

/// Held while reading an archive (extracting from it).
pub struct ReadGuard(Vec<u16>);

impl Drop for ReadGuard {
    fn drop(&mut self) {
        release(&self.0, |st| st.readers -= 1);
    }
}

/// Held while rewriting an archive.
pub struct WriteGuard(Vec<u16>);

impl Drop for WriteGuard {
    fn drop(&mut self) {
        release(&self.0, |st| st.writer = false);
    }
}

/// Waits until no write runs or waits on `archive`; None if `cancel` turns true first.
pub fn read(archive: &WPath, cancel: &AtomicBool) -> Option<ReadGuard> {
    let k = key(archive);
    wait(
        &k,
        cancel,
        |st| !st.writer && st.writers_waiting == 0,
        |st| st.readers += 1,
        |_| {},
    )
    .then_some(ReadGuard(k))
}

/// Waits until nothing reads or writes `archive`; reads asked for meanwhile wait behind
/// it. None if `cancel` turns true first.
pub fn write(archive: &WPath, cancel: &AtomicBool) -> Option<WriteGuard> {
    let k = key(archive);
    {
        let g = gates();
        let mut states = g.states.lock().unwrap_or_else(PoisonError::into_inner);
        states.entry(k.clone()).or_default().writers_waiting += 1;
    }
    let got = wait(
        &k,
        cancel,
        |st| !st.writer && st.readers == 0,
        |st| {
            st.writers_waiting -= 1;
            st.writer = true;
        },
        |st| st.writers_waiting -= 1,
    );
    if !got {
        release(&k, |_| {});
    }
    got.then_some(WriteGuard(k))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    fn p(s: &str) -> WPath {
        WPath::parse(s).unwrap()
    }

    #[test]
    fn readers_share() {
        let no = AtomicBool::new(false);
        let a = read(&p(r"C:\g\share.zip"), &no).unwrap();
        let b = read(&p(r"C:\g\share.zip"), &no).unwrap();
        drop((a, b));
    }

    #[test]
    fn writer_waits_for_readers() {
        let no = AtomicBool::new(false);
        let r = read(&p(r"C:\g\w1.zip"), &no).unwrap();
        let (tx, rx) = channel();
        std::thread::scope(|s| {
            s.spawn(|| {
                let w = write(&p(r"C:\g\w1.zip"), &AtomicBool::new(false)).unwrap();
                tx.send(()).unwrap();
                drop(w);
            });
            assert!(
                rx.recv_timeout(Duration::from_millis(300)).is_err(),
                "waits"
            );
            drop(r);
            assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok(), "then goes");
        });
    }

    #[test]
    fn readers_wait_for_waiting_writer() {
        let no = AtomicBool::new(false);
        let first = read(&p(r"C:\g\w2.zip"), &no).unwrap();
        let (wtx, wrx) = channel();
        let (rtx, rrx) = channel();
        std::thread::scope(|s| {
            s.spawn(|| {
                let w = write(&p(r"C:\g\w2.zip"), &AtomicBool::new(false)).unwrap();
                wtx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(100));
                drop(w);
            });
            std::thread::sleep(Duration::from_millis(100)); // the writer is waiting now
            s.spawn(|| {
                let r = read(&p(r"C:\g\w2.zip"), &AtomicBool::new(false)).unwrap();
                rtx.send(()).unwrap();
                drop(r);
            });
            assert!(
                rrx.recv_timeout(Duration::from_millis(300)).is_err(),
                "behind the writer"
            );
            drop(first);
            assert!(wrx.recv_timeout(Duration::from_secs(5)).is_ok());
            assert!(rrx.recv_timeout(Duration::from_secs(5)).is_ok());
        });
    }

    #[test]
    fn cancel_while_waiting_returns_none() {
        let no = AtomicBool::new(false);
        let r = read(&p(r"C:\g\c.zip"), &no).unwrap();
        let cancel = AtomicBool::new(false);
        std::thread::scope(|s| {
            let h = s.spawn(|| write(&p(r"C:\g\c.zip"), &cancel).is_none());
            std::thread::sleep(Duration::from_millis(100));
            cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            assert!(h.join().unwrap());
        });
        drop(r);
        // The gate is usable again.
        drop(write(&p(r"C:\g\c.zip"), &no).unwrap());
    }

    #[test]
    fn different_archives_do_not_block() {
        let no = AtomicBool::new(false);
        let w = write(&p(r"C:\g\one.zip"), &no).unwrap();
        let other = write(&p(r"C:\g\two.zip"), &no).unwrap();
        drop((w, other));
    }

    #[test]
    fn volumes_of_one_set_share_a_gate() {
        let no = AtomicBool::new(false);
        let r = read(&p(r"C:\g\s.part2.rar"), &no).unwrap();
        let (tx, rx) = channel();
        std::thread::scope(|s| {
            s.spawn(|| {
                let w = write(&p(r"C:\g\s.part1.rar"), &AtomicBool::new(false)).unwrap();
                tx.send(()).unwrap();
                drop(w);
            });
            assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
            drop(r);
            assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());
        });
    }
}
