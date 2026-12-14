//! System small-icon image list, looked up by extension only, and the icons of special
//! folders.
//!
//! `SHGFI_USEFILEATTRIBUTES` makes the shell answer from the registry (file type
//! associations) without touching the file, so this is safe on the UI thread.
//! Per-file icons (exe, ico, lnk) come in a later milestone, from a worker thread.
//!
//! Special folders (Documents, Downloads, Fonts...) are folders customized with a
//! `desktop.ini`; Explorer reads it only for folders with the read-only or system attribute,
//! and so do we. The shell is then asked about the folder itself, which reads that small
//! file: done only on local drives (never a share, an optical disc or an archive), once per
//! folder, the answer kept. It is asked on a worker thread (`Lookups`): the list shows the
//! plain folder icon at once and the folder's own when the answer is in, so a stick or a
//! sleeping disk cannot hold up the painting of the panel.

use sc_core::entry::{ATTR_READONLY, ATTR_SYSTEM, Entry};
use sc_core::path::WPath;
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES, GetDriveTypeW,
};
use windows::Win32::UI::Controls::HIMAGELIST;
use windows::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_SMALLICON, SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW,
};
use windows::core::PCWSTR;

pub struct Icons {
    pub image_list: HIMAGELIST,
    pub folder: i32,
    file: i32,
    by_ext: ExtCache,
    /// Icon of each special folder asked about, by folded full path; [`ASKED`] while the
    /// answer is on its way.
    special: ExtCache,
    /// The worker that asks the shell about special folders, once one was needed.
    lookups: Option<Lookups>,
}

/// In `Icons::special`: the shell is being asked about this folder.
const ASKED: i32 = -2;

/// A worker thread that asks about folders (`ask`) and tells the window (`told`) when
/// answers wait in `answers`. It ends when this is dropped.
struct Lookups {
    /// (key in `Icons::special`, full path with its NUL).
    ask: Sender<(Vec<u16>, Vec<u16>)>,
    answers: Receiver<(Vec<u16>, i32)>,
}

impl Lookups {
    /// Starts the worker, which finds a folder's icon with `find` and calls `told` after
    /// each answer. None when no thread can be had.
    fn start(find: fn(&[u16]) -> i32, told: Box<dyn Fn() + Send>) -> Option<Lookups> {
        let (ask, asked) = channel::<(Vec<u16>, Vec<u16>)>();
        let (answer, answers) = channel();
        std::thread::Builder::new()
            .name("sc-folder-icons".into())
            .spawn(move || {
                // The shell wants COM on the thread that asks it.
                let _com = sc_shell::ComApartment::init_sta();
                for (key, path) in asked {
                    if answer.send((key, find(&path))).is_err() {
                        break;
                    }
                    told();
                }
            })
            .ok()?;
        Some(Lookups { ask, answers })
    }
}

/// Longest path handed to the shell: it does not take the `\\?\` form.
const MAX_SHELL_PATH: usize = 259;

/// Whether a folder may have a `desktop.ini` icon: Explorer reads it only for folders
/// with the read-only or system attribute. Links (junctions, symbolic links) are left out.
pub fn may_be_special(e: &Entry) -> bool {
    e.is_dir() && !e.is_link() && e.attrs & (ATTR_READONLY | ATTR_SYSTEM) != 0
}

/// Whether the folders under `dir` are on a local drive whose folders may be asked about
/// (fixed, removable or RAM disk): not a share, a mapped network drive or an optical disc.
/// GetDriveTypeW does not touch the media.
pub fn special_icons_allowed(dir: &WPath) -> bool {
    let w = dir.as_wide();
    let (Some(&letter), Some(&colon)) = (w.first(), w.get(1)) else {
        return false;
    };
    if colon != u16::from(b':') || !(letter < 128 && (letter as u8).is_ascii_alphabetic()) {
        return false;
    }
    let root = [letter, colon, u16::from(b'\\'), 0];
    // SAFETY: NUL-terminated root path.
    let kind = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
    // DRIVE_REMOVABLE, DRIVE_FIXED, DRIVE_RAMDISK.
    matches!(kind, 2 | 3 | 6)
}

/// Most extensions remembered at once.
const MAX_CACHED_EXTS: usize = 512;

/// Icon index by folded extension, holding at most [`MAX_CACHED_EXTS`] entries: when full
/// it starts over, so folders full of odd extensions cannot grow it without limit. Asking
/// the shell again is cheap, and the indexes stay valid (they point into the system image
/// list).
#[derive(Default)]
struct ExtCache(HashMap<Vec<u16>, i32>);

impl ExtCache {
    fn get(&self, key: &[u16]) -> Option<i32> {
        self.0.get(key).copied()
    }

    fn insert(&mut self, key: Vec<u16>, index: i32) {
        if self.0.len() >= MAX_CACHED_EXTS {
            self.0.clear();
        }
        self.0.insert(key, index);
    }
}

impl Icons {
    pub fn new() -> Self {
        let mut folder_name: Vec<u16> = "folder\0".encode_utf16().collect();
        let (image_list, folder) = query(&mut folder_name, FILE_ATTRIBUTE_DIRECTORY);
        let mut file_name: Vec<u16> = "file\0".encode_utf16().collect();
        let (_, file) = query(&mut file_name, FILE_ATTRIBUTE_NORMAL);
        Self {
            image_list,
            folder,
            file,
            by_ext: ExtCache::default(),
            special: ExtCache::default(),
            lookups: None,
        }
    }

    /// The icon Explorer shows for the folder `name` in `dir`: its own when it is a special
    /// folder, else the plain folder. The caller checks [`may_be_special`] and
    /// [`special_icons_allowed`] first. The shell is asked once per folder, on a worker:
    /// until its answer is in (`take_answers`, after `told` was called on that thread)
    /// the plain folder icon is given.
    pub fn for_special_folder(
        &mut self,
        dir: &WPath,
        name: &[u16],
        told: impl FnOnce() -> Box<dyn Fn() + Send>,
    ) -> i32 {
        let path = dir.join(name);
        let path = path.as_wide();
        if path.len() > MAX_SHELL_PATH {
            return self.folder;
        }
        let key: Vec<u16> = path
            .iter()
            .map(|&c| sc_core::sort::fold(c) as u16)
            .collect();
        if let Some(i) = self.special.get(&key) {
            return if i == ASKED { self.folder } else { i };
        }
        let mut full: Vec<u16> = path.to_vec();
        full.push(0);
        if self.lookups.is_none() {
            self.lookups = Lookups::start(query_real, told());
        }
        match &self.lookups {
            Some(l) if l.ask.send((key.clone(), full.clone())).is_ok() => {
                self.special.insert(key, ASKED);
                self.folder
            }
            // No worker to be had: asked here, as it was before there was one.
            _ => {
                let idx = query_real(&full);
                let idx = if idx < 0 { self.folder } else { idx };
                self.special.insert(key, idx);
                idx
            }
        }
    }

    /// Takes in the answers the worker has ready; true when a folder's icon is another
    /// than the plain one the list was given, so that it has to be painted again.
    pub fn take_answers(&mut self) -> bool {
        let Some(lookups) = &self.lookups else {
            return false;
        };
        let answers: Vec<(Vec<u16>, i32)> = lookups.answers.try_iter().collect();
        let mut changed = false;
        for (key, idx) in answers {
            // Forgotten meanwhile (Ctrl+R): asked again when it is painted next.
            if self.special.get(&key) != Some(ASKED) {
                continue;
            }
            let idx = if idx < 0 { self.folder } else { idx };
            changed |= idx != self.folder;
            self.special.insert(key, idx);
        }
        changed
    }

    /// Forgets the special folder icons, so they are asked again (F5 refresh, a changed
    /// `desktop.ini`).
    pub fn forget_special_folders(&mut self) {
        self.special.0.clear();
    }

    /// Icon index for a file with extension `ext` (no dot; may be empty).
    pub fn for_ext(&mut self, ext: &[u16]) -> i32 {
        if ext.is_empty() {
            return self.file;
        }
        // Folded on the stack: this is asked for every painted row, and nearly always
        // finds the extension.
        let mut stack = [0u16; 32];
        if let Some(folded) = stack.get_mut(..ext.len()) {
            for (to, &c) in folded.iter_mut().zip(ext) {
                *to = sc_core::sort::fold(c) as u16;
            }
            if let Some(i) = self.by_ext.get(folded) {
                return i;
            }
        }
        let key: Vec<u16> = ext.iter().map(|&c| sc_core::sort::fold(c) as u16).collect();
        if let Some(i) = self.by_ext.get(&key) {
            return i;
        }
        let mut name: Vec<u16> = "x.".encode_utf16().collect();
        name.extend_from_slice(&key);
        name.push(0);
        let (_, idx) = query(&mut name, FILE_ATTRIBUTE_NORMAL);
        let idx = if idx < 0 { self.file } else { idx };
        self.by_ext.insert(key, idx);
        idx
    }
}

/// Returns the system image list and the icon index for `name` (NUL-terminated).
fn query(name: &mut [u16], attrs: FILE_FLAGS_AND_ATTRIBUTES) -> (HIMAGELIST, i32) {
    let mut info = SHFILEINFOW::default();
    // SAFETY: name is NUL-terminated; info is a valid out struct of the size passed.
    // With SHGFI_SYSICONINDEX the return value is the system image list handle, which
    // is owned by the shell and must not be destroyed.
    let himl = unsafe {
        SHGetFileInfoW(
            PCWSTR(name.as_ptr()),
            attrs,
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES,
        )
    };
    let index = if himl == 0 { -1 } else { info.iIcon };
    (HIMAGELIST(himl as _), index)
}

/// The system image list index of the icon of the existing file or folder `path`
/// (NUL-terminated, not in the `\\?\` form), or -1. The shell reads the item: a folder's
/// `desktop.ini`, for one.
fn query_real(path: &[u16]) -> i32 {
    let mut info = SHFILEINFOW::default();
    // SAFETY: path is NUL-terminated; info is a valid out struct of the size passed. The
    // returned image list is the shell's, not destroyed here. The UI thread has COM
    // (OleInitialize, for drag and drop).
    let himl = unsafe {
        SHGetFileInfoW(
            PCWSTR(path.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX | SHGFI_SMALLICON,
        )
    };
    if himl == 0 { -1 } else { info.iIcon }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_are_asked_about_on_a_worker() {
        fn find(path: &[u16]) -> i32 {
            // The "icon" of a path is its length; a path that starts with x has none.
            if path.first() == Some(&u16::from(b'x')) {
                -1
            } else {
                path.len() as i32
            }
        }
        let (told_tx, told_rx) = channel();
        let lookups = Lookups::start(
            find,
            Box::new(move || {
                let _ = told_tx.send(());
            }),
        )
        .expect("a worker");
        let w = |s: &str| -> Vec<u16> { s.encode_utf16().collect() };
        lookups.ask.send((w("K1"), w("abc"))).unwrap();
        lookups.ask.send((w("K2"), w("xy"))).unwrap();
        for _ in 0..2 {
            told_rx
                .recv_timeout(std::time::Duration::from_secs(30))
                .expect("told of an answer");
        }
        let got: Vec<(Vec<u16>, i32)> = lookups.answers.try_iter().collect();
        assert_eq!(got, [(w("K1"), 3), (w("K2"), -1)]);
    }

    #[test]
    fn the_extension_cache_stays_bounded() {
        let mut cache = ExtCache::default();
        let ext = |i: usize| format!("e{i}").encode_utf16().collect::<Vec<u16>>();
        for i in 0..MAX_CACHED_EXTS * 3 {
            cache.insert(ext(i), i as i32);
            assert!(cache.0.len() <= MAX_CACHED_EXTS, "{} at {i}", cache.0.len());
        }
        // The latest answer is always there.
        let last = MAX_CACHED_EXTS * 3 - 1;
        assert_eq!(cache.get(&ext(last)), Some(last as i32));
    }

    #[test]
    fn only_read_only_or_system_folders_may_be_special() {
        use sc_core::entry::{ATTR_DIRECTORY, ATTR_HIDDEN, ATTR_REPARSE_POINT};
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let dir = |attrs| Entry::new(&w("Documents"), 0, 0, ATTR_DIRECTORY | attrs);
        assert!(may_be_special(&dir(ATTR_READONLY)));
        assert!(may_be_special(&dir(ATTR_SYSTEM)));
        assert!(!may_be_special(&dir(0)));
        assert!(!may_be_special(&dir(ATTR_HIDDEN)));
        assert!(!may_be_special(&Entry::new(
            &w("a.txt"),
            1,
            0,
            ATTR_READONLY
        )));
        let mut junction = dir(ATTR_SYSTEM | ATTR_HIDDEN | ATTR_REPARSE_POINT);
        junction.reparse_tag = 0xA000_0003;
        assert!(!may_be_special(&junction));
    }

    #[test]
    fn special_icons_only_on_drive_letters() {
        for p in [r"\\srv\share", r"\\", "sftp:host"] {
            if let Some(p) = WPath::parse(p) {
                assert!(!special_icons_allowed(&p), "{p:?}");
            }
        }
    }

    #[test]
    fn a_special_folder_gets_its_own_icon() {
        // The Windows Fonts folder is a system folder with a desktop.ini on every Windows.
        let Ok(windir) = std::env::var("SystemRoot") else {
            return;
        };
        let dir = WPath::parse(&windir).unwrap();
        if !special_icons_allowed(&dir) {
            return;
        }
        let _com = sc_shell::ComApartment::init_sta();
        let mut icons = Icons::new();
        let fonts: Vec<u16> = "Fonts".encode_utf16().collect();
        let (told_tx, told_rx) = channel();
        let told = || -> Box<dyn Fn() + Send> {
            let tx = told_tx.clone();
            Box::new(move || {
                let _ = tx.send(());
            })
        };
        // At once the plain folder: the shell is asked on the worker.
        assert_eq!(icons.for_special_folder(&dir, &fonts, told), icons.folder);
        // Asked once: while the answer is on its way (or waits to be taken in) nothing
        // more is sent.
        assert_eq!(icons.for_special_folder(&dir, &fonts, told), icons.folder);
        told_rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("told of the answer");
        assert!(told_rx.try_recv().is_err(), "one question, one answer");
        icons.take_answers();
        let idx = icons.for_special_folder(&dir, &fonts, told);
        assert!(idx >= 0);
        assert_ne!(idx, icons.folder, "Fonts has its own icon");
        assert!(told_rx.try_recv().is_err(), "the answer is kept");
    }
}
