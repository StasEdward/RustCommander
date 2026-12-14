//! One file copy through `CopyFile2`, with progress, pause and cancel.
//!
//! Pause blocks inside the progress callback, so the file handles stay open and resume
//! continues where the copy stopped. Several lanes may share one [`Control`].

use crate::path::WPath;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use windows::Win32::Storage::FileSystem::{
    COPY_FILE_COPY_SYMLINK, COPY_FILE_FAIL_IF_EXISTS, COPY_FILE_NO_BUFFERING,
    COPYFILE2_CALLBACK_CHUNK_FINISHED, COPYFILE2_EXTENDED_PARAMETERS, COPYFILE2_MESSAGE,
    COPYFILE2_MESSAGE_ACTION, COPYFILE2_PROGRESS_CANCEL, COPYFILE2_PROGRESS_CONTINUE, CopyFile2,
    DeleteFileW, FILE_ATTRIBUTE_NORMAL, GetFileAttributesW, INVALID_FILE_ATTRIBUTES,
    SetFileAttributesW,
};
use windows::core::PCWSTR;

/// `HRESULT_FROM_WIN32(ERROR_REQUEST_ABORTED)`: what a cancelled copy returns.
pub const E_ABORTED: i32 = 0x8007_04D3u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_PRIVILEGE_NOT_HELD)`: no right to create a symbolic link.
const E_PRIVILEGE_NOT_HELD: i32 = 0x8007_0522u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_FILE_EXISTS)`: the target exists (FAIL_IF_EXISTS).
const E_FILE_EXISTS: i32 = 0x8007_0050u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_ALREADY_EXISTS)`: the target exists.
const E_ALREADY_EXISTS: i32 = 0x8007_00B7u32 as i32;

/// Files this large are copied without the system cache.
const NO_BUFFERING_FROM: u64 = 256 << 20;

/// Pause and cancel shared by every lane of a job.
#[derive(Debug, Default)]
pub struct Control {
    pub paused: Mutex<bool>,
    pub cv: Condvar,
    pub cancel: AtomicBool,
    /// Set by a job that removes the source once its copy is written (a move out of an
    /// archive): each extracted file is then flushed to the disk before it is closed. Any
    /// other extraction leaves that to the system's cache, as a plain copy does.
    pub flush_files: AtomicBool,
}

impl Control {
    fn lock(&self) -> MutexGuard<'_, bool> {
        self.paused.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lanes stop at their next finished chunk.
    pub fn pause(&self) {
        *self.lock() = true;
    }

    pub fn resume(&self) {
        *self.lock() = false;
        self.cv.notify_all();
    }

    /// Stops every lane, paused ones included.
    pub fn cancel(&self) {
        // Set under the lock so a waiter cannot miss it between its check and its wait.
        let _g = self.lock();
        self.cancel.store(true, Ordering::SeqCst);
        self.cv.notify_all();
    }

    pub fn is_paused(&self) -> bool {
        *self.lock()
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// Blocks while paused. Returns `false` once cancelled.
    pub fn wait_if_paused(&self) -> bool {
        let mut paused = self.lock();
        while *paused && !self.is_cancelled() {
            paused = self.cv.wait(paused).unwrap_or_else(PoisonError::into_inner);
        }
        !self.is_cancelled()
    }
}

/// Progress of one lane, read by the job on a timer.
#[derive(Debug, Default)]
pub struct Counters {
    /// Bytes copied by this lane over all its files. A file that fails or is cancelled
    /// counts nothing: its bytes are taken back out when `copy_file` returns `Err`.
    pub bytes_done: AtomicU64,
    /// Bytes copied of the current file; reset to 0 when `copy_file` returns `Err`.
    pub file_done: AtomicU64,
    /// Size of the current file.
    pub file_total: AtomicU64,
}

struct Context<'a> {
    ctl: &'a Control,
    counters: &'a Counters,
}

/// Copies `src` to `dst`, which must not exist. `size` is the source size from the plan;
/// `link` marks a file symbolic link, copied as a link when the privilege allows it.
///
/// Returns the failure HRESULT; a cancel gives [`E_ABORTED`]. A failed or cancelled copy
/// leaves no target behind and adds nothing to `counters.bytes_done`; a target that was
/// already there (or that CopyFile2 reports as existing) is never deleted.
pub fn copy_file(
    src: &WPath,
    dst: &WPath,
    size: u64,
    link: bool,
    ctl: &Control,
    counters: &Counters,
) -> Result<(), i32> {
    let src_w = src.to_extended();
    let dst_w = dst.to_extended();
    let dst_existed = exists(&dst_w);
    counters.file_done.store(0, Ordering::Relaxed);
    counters.file_total.store(size, Ordering::Relaxed);

    let mut flags = COPY_FILE_COPY_SYMLINK | COPY_FILE_FAIL_IF_EXISTS;
    if size >= NO_BUFFERING_FROM {
        flags |= COPY_FILE_NO_BUFFERING;
    }
    let ctx = Context { ctl, counters };
    let mut res = run(&src_w, &dst_w, flags, &ctx);
    if res == Err(E_PRIVILEGE_NOT_HELD) && link && !dst_existed {
        // No right to create a link: copy the data it points to instead.
        cleanup(&dst_w);
        uncount(counters);
        res = run(&src_w, &dst_w, flags & !COPY_FILE_COPY_SYMLINK, &ctx);
    }
    if let Err(hr) = res {
        uncount(counters);
        if should_clean_up(hr, dst_existed) {
            cleanup(&dst_w);
        }
    }
    res
}

/// Takes the bytes credited for the current file back out of the lane's total.
fn uncount(counters: &Counters) {
    let credited = counters.file_done.swap(0, Ordering::Relaxed);
    counters.bytes_done.fetch_sub(credited, Ordering::Relaxed);
}

/// Whether a failed copy may have left a partial target of ours. Not when the target
/// was there before the call, nor when CopyFile2 says it exists: then CopyFile2 did not
/// create it (someone else may have, after our check), and it must not be deleted.
fn should_clean_up(hr: i32, dst_existed: bool) -> bool {
    !dst_existed && hr != E_FILE_EXISTS && hr != E_ALREADY_EXISTS
}

fn run(
    src: &[u16],
    dst: &[u16],
    flags: windows::Win32::Storage::FileSystem::COPYFILE_FLAGS,
    ctx: &Context<'_>,
) -> Result<(), i32> {
    let params = COPYFILE2_EXTENDED_PARAMETERS {
        dwSize: size_of::<COPYFILE2_EXTENDED_PARAMETERS>() as u32,
        dwCopyFlags: flags,
        pfCancel: std::ptr::null_mut(),
        pProgressRoutine: Some(progress),
        pvCallbackContext: ctx as *const Context<'_> as *mut c_void,
    };
    // SAFETY: `src` and `dst` are NUL-terminated UTF-16 paths and `params` and `ctx` live
    // until CopyFile2 returns; the callback runs only on this thread during the call.
    unsafe { CopyFile2(PCWSTR(src.as_ptr()), PCWSTR(dst.as_ptr()), Some(&params)) }
        .map_err(|e| e.code().0)
}

unsafe extern "system" fn progress(
    msg: *const COPYFILE2_MESSAGE,
    context: *const c_void,
) -> COPYFILE2_MESSAGE_ACTION {
    // SAFETY: CopyFile2 passes back the `Context` that `run` keeps alive for the whole
    // call, and a message valid for the duration of this callback.
    let (ctx, msg) = unsafe { (&*(context as *const Context<'_>), &*msg) };
    if msg.Type != COPYFILE2_CALLBACK_CHUNK_FINISHED {
        return COPYFILE2_PROGRESS_CONTINUE;
    }
    // SAFETY: `Type` says the union holds the ChunkFinished variant.
    let info = unsafe { msg.Info.ChunkFinished };
    let done = info.uliTotalBytesTransferred;
    let prev = ctx.counters.file_done.swap(done, Ordering::Relaxed);
    ctx.counters
        .bytes_done
        .fetch_add(done.saturating_sub(prev), Ordering::Relaxed);
    ctx.counters
        .file_total
        .store(info.uliTotalFileSize, Ordering::Relaxed);
    if ctx.ctl.is_cancelled() || !ctx.ctl.wait_if_paused() {
        COPYFILE2_PROGRESS_CANCEL
    } else {
        COPYFILE2_PROGRESS_CONTINUE
    }
}

/// Whether anything (a link included, not followed) exists at the NUL-terminated `path`.
fn exists(path: &[u16]) -> bool {
    // SAFETY: `path` is a NUL-terminated UTF-16 string that outlives the call.
    unsafe { GetFileAttributesW(PCWSTR(path.as_ptr())) != INVALID_FILE_ATTRIBUTES }
}

/// Deletes a partial target, read-only or not. Errors are ignored: nothing may be there.
fn cleanup(path: &[u16]) {
    let p = PCWSTR(path.as_ptr());
    // SAFETY: `path` is a NUL-terminated UTF-16 string that outlives both calls.
    unsafe {
        if DeleteFileW(p).is_err() && exists(path) {
            let _ = SetFileAttributesW(p, FILE_ATTRIBUTE_NORMAL);
            let _ = DeleteFileW(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant, SystemTime};
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW,
    };
    use windows::core::PCWSTR;

    const ABORTED: i32 = 0x8007_04D3u32 as i32;
    const FILE_EXISTS: i32 = 0x8007_0050u32 as i32;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Tmp {
            let p = std::env::temp_dir().join(format!("sc_file_{tag}_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
        fn path(&self, rel: &str) -> PathBuf {
            self.0.join(rel)
        }
        /// A file of real (non-sparse) data in a recognisable pattern.
        fn data_file(&self, rel: &str, len: usize) -> PathBuf {
            let p = self.path(rel);
            let mut f = std::io::BufWriter::new(std::fs::File::create(&p).unwrap());
            let chunk: Vec<u8> = (0..1usize << 20).map(|i| (i * 31 % 251) as u8).collect();
            let mut left = len;
            while left > 0 {
                let n = left.min(chunk.len());
                f.write_all(&chunk[..n]).unwrap();
                left -= n;
            }
            f.flush().unwrap();
            p
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn wp(p: &Path) -> WPath {
        WPath::parse(&p.to_string_lossy()).unwrap()
    }

    fn wait_until(what: &str, cond: impl Fn() -> bool) {
        let start = Instant::now();
        while !cond() {
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "timed out waiting for {what}"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Cancels on drop so a failed assertion never leaves a copy thread blocked forever.
    struct CancelOnDrop<'a>(&'a Control);
    impl Drop for CancelOnDrop<'_> {
        fn drop(&mut self) {
            self.0.cancel();
        }
    }

    const BIG: usize = 300 << 20;
    /// Just over one chunk.
    const SMALL: usize = 8 << 20;

    #[test]
    fn copies_data_attrs_and_times() {
        let t = Tmp::new("attrs");
        let src = t.data_file("src.bin", 3 << 20);
        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        std::fs::File::options()
            .write(true)
            .open(&src)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        let wide = wp(&src).to_extended();
        // SAFETY: `wide` is a NUL-terminated UTF-16 path that outlives the call.
        unsafe {
            SetFileAttributesW(
                PCWSTR(wide.as_ptr()),
                FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_ARCHIVE,
            )
        }
        .unwrap();
        let dst = t.path("dst.bin");
        let (ctl, counters) = (Control::default(), Counters::default());

        let res = copy_file(&wp(&src), &wp(&dst), 3 << 20, false, &ctl, &counters);

        assert_eq!(res, Ok(()));
        assert_eq!(std::fs::read(&src).unwrap(), std::fs::read(&dst).unwrap());
        use std::os::windows::fs::MetadataExt;
        let md = std::fs::metadata(&dst).unwrap();
        let want = FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_ARCHIVE.0;
        assert_eq!(md.file_attributes() & want, want);
        assert_eq!(md.modified().unwrap(), mtime);
        assert_eq!(counters.bytes_done.load(Ordering::Relaxed), 3 << 20);
        assert_eq!(counters.file_done.load(Ordering::Relaxed), 3 << 20);
        assert_eq!(counters.file_total.load(Ordering::Relaxed), 3 << 20);
    }

    #[test]
    fn fail_if_exists() {
        let t = Tmp::new("exists");
        let src = t.data_file("src.bin", 4096);
        let dst = t.path("dst.bin");
        std::fs::write(&dst, b"keep").unwrap();
        let (ctl, counters) = (Control::default(), Counters::default());

        let res = copy_file(&wp(&src), &wp(&dst), 4096, false, &ctl, &counters);

        assert_eq!(res, Err(FILE_EXISTS));
        assert_eq!(std::fs::read(&dst).unwrap(), b"keep");
    }

    #[test]
    fn pause_blocks_and_resume_finishes() {
        let t = Tmp::new("pause");
        let src = t.data_file("src.bin", BIG);
        let dst = t.path("dst.bin");
        let (ctl, counters) = (Control::default(), Counters::default());
        // Paused before the start, so the first progress callback blocks: no race with a
        // fast disk finishing the whole copy before the test can pause it.
        ctl.pause();

        std::thread::scope(|s| {
            let _guard = CancelOnDrop(&ctl);
            let h = s.spawn(|| copy_file(&wp(&src), &wp(&dst), BIG as u64, false, &ctl, &counters));
            wait_until("first chunk", || {
                counters.bytes_done.load(Ordering::Relaxed) > 0
            });
            let first = counters.bytes_done.load(Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(300));
            assert_eq!(
                counters.bytes_done.load(Ordering::Relaxed),
                first,
                "bytes moved while paused"
            );
            assert!(!h.is_finished(), "copy finished while paused");
            ctl.resume();
            assert_eq!(h.join().unwrap(), Ok(()));
        });

        assert_eq!(std::fs::metadata(&dst).unwrap().len(), BIG as u64);
        assert_eq!(counters.bytes_done.load(Ordering::Relaxed), BIG as u64);
        assert_eq!(counters.file_total.load(Ordering::Relaxed), BIG as u64);
    }

    #[test]
    fn cancel_leaves_no_target() {
        let t = Tmp::new("cancel");
        let src = t.data_file("src.bin", SMALL);
        let dst = t.path("dst.bin");
        let (ctl, counters) = (Control::default(), Counters::default());
        // Set up front, so the first finished chunk sees it: the target is part-written
        // when the copy is cancelled, whatever the disk speed. Cancel is only checked
        // there, so `Err(ABORTED)` itself shows that a chunk was copied.
        ctl.cancel();

        let res = copy_file(&wp(&src), &wp(&dst), SMALL as u64, false, &ctl, &counters);

        assert_eq!(res, Err(ABORTED));
        assert!(!dst.exists(), "partial target left behind");
        assert_eq!(
            counters.bytes_done.load(Ordering::Relaxed),
            0,
            "cancelled bytes counted"
        );
        assert_eq!(counters.file_done.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn existing_target_is_never_cleaned_up() {
        let other = 0x8007_0005u32 as i32; // E_ACCESSDENIED
        assert!(should_clean_up(ABORTED, false));
        assert!(should_clean_up(other, false));
        // CopyFile2 did not create it: someone else may have, after our check.
        assert!(!should_clean_up(FILE_EXISTS, false));
        assert!(!should_clean_up(0x8007_00B7u32 as i32, false));
        // It was there before the call.
        assert!(!should_clean_up(ABORTED, true));
        assert!(!should_clean_up(other, true));
    }

    #[test]
    fn cancel_while_paused_cleans_up() {
        let t = Tmp::new("cancel_paused");
        let src = t.data_file("src.bin", BIG);
        let dst = t.path("dst.bin");
        let (ctl, counters) = (Control::default(), Counters::default());
        ctl.pause();

        std::thread::scope(|s| {
            let _guard = CancelOnDrop(&ctl);
            let h = s.spawn(|| copy_file(&wp(&src), &wp(&dst), BIG as u64, false, &ctl, &counters));
            wait_until("first chunk", || {
                counters.bytes_done.load(Ordering::Relaxed) > 0
            });
            let start = Instant::now();
            ctl.cancel();
            assert_eq!(h.join().unwrap(), Err(ABORTED));
            assert!(
                start.elapsed() < Duration::from_secs(1),
                "cancel took {:?}",
                start.elapsed()
            );
        });

        assert!(!dst.exists(), "partial target left behind");
        assert_eq!(
            counters.bytes_done.load(Ordering::Relaxed),
            0,
            "cancelled bytes counted"
        );
        assert_eq!(counters.file_done.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn wait_if_paused_wakes_every_waiter() {
        let ctl = Control::default();
        assert!(ctl.wait_if_paused(), "not paused: returns at once");
        ctl.pause();
        std::thread::scope(|s| {
            let _guard = CancelOnDrop(&ctl);
            let a = s.spawn(|| ctl.wait_if_paused());
            let b = s.spawn(|| ctl.wait_if_paused());
            std::thread::sleep(Duration::from_millis(50));
            assert!(!a.is_finished() && !b.is_finished());
            ctl.resume();
            assert!(a.join().unwrap() && b.join().unwrap());
        });
        ctl.pause();
        std::thread::scope(|s| {
            let a = s.spawn(|| ctl.wait_if_paused());
            std::thread::sleep(Duration::from_millis(50));
            ctl.cancel();
            assert!(!a.join().unwrap(), "cancel reports false");
        });
    }

    #[test]
    fn copies_file_symlink_as_link() {
        let t = Tmp::new("link");
        let target = t.data_file("target.bin", 4096);
        let link = t.path("link.bin");
        if std::os::windows::fs::symlink_file(&target, &link).is_err() {
            eprintln!("skipped: cannot create symlinks here (no privilege / developer mode)");
            return;
        }
        let dst = t.path("dst.bin");
        let (ctl, counters) = (Control::default(), Counters::default());

        let res = copy_file(&wp(&link), &wp(&dst), 0, true, &ctl, &counters);

        assert_eq!(res, Ok(()));
        assert!(
            std::fs::symlink_metadata(&dst)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read_link(&dst).unwrap(), target);
    }
}
