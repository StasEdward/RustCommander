//! Files on the system clipboard, as Explorer puts them there and takes them: the shell's
//! data object (`CF_HDROP`, shell ID lists, file names) plus "Preferred DropEffect", which
//! says whether the files were copied (Ctrl+C) or cut (Ctrl+X).
//!
//! Everything runs on the UI thread, inside an [`crate::OleApartment`].

use crate::dnd::{data_object_for_paths, has_files, hdrop_paths};
use windows::Win32::Foundation::{CLIPBRD_E_CANT_OPEN, GlobalFree, HGLOBAL};
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber, OpenClipboard,
    RegisterClipboardFormatW,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::{
    DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, OleFlushClipboard, OleGetClipboard,
    OleSetClipboard, ReleaseStgMedium,
};
use windows::Win32::UI::Shell::CFSTR_PREFERREDDROPEFFECT;
use windows::core::{Error, Result};

/// Files read from the clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardFiles {
    /// Full paths, as the source wrote them.
    pub paths: Vec<Vec<u16>>,
    /// Cut rather than copied: the files are to be moved.
    pub cut: bool,
    /// The clipboard's sequence number when they were read: [`clear_if_unchanged`] takes
    /// it, so that what was put there since is left alone.
    pub sequence: u32,
}

/// The "Preferred DropEffect" a source writes: copy (with link, as Explorer offers it) or
/// move for files that were cut.
pub fn preferred_effect(cut: bool) -> u32 {
    if cut {
        DROPEFFECT_MOVE.0
    } else {
        DROPEFFECT_COPY.0 | DROPEFFECT_LINK.0
    }
}

/// Whether a "Preferred DropEffect" means the files were cut: move offered and copy not.
/// (A source that allows both left the choice to the target, which copies.)
pub fn is_cut(effect: u32) -> bool {
    effect & DROPEFFECT_MOVE.0 != 0 && effect & DROPEFFECT_COPY.0 == 0
}

/// Puts `paths` (full paths, NUL-free) on the clipboard as files, cut ones to be moved by
/// whoever pastes them. The data is rendered there at once, so it stays after we exit.
pub fn put_files(paths: &[Vec<u16>], cut: bool) -> Result<()> {
    let data = data_object_for_paths(paths)?;
    set_effect(&data, preferred_effect(cut))?;
    // SAFETY: data is a live data object; OLE holds its own reference until the flush
    // renders every format into the clipboard and releases it.
    retry_busy(|| unsafe { OleSetClipboard(&data) })?;
    // SAFETY: no preconditions; renders what OLE holds and lets it go.
    retry_busy(|| unsafe { OleFlushClipboard() })
}

/// The files on the clipboard; Ok(None) when it holds none (text, a picture, virtual
/// files). An error when it stays busy: another program (clipboard history, a clipboard
/// manager) has it open.
pub fn files() -> Result<Option<ClipboardFiles>> {
    retry_busy(|| {
        // SAFETY: no preconditions; read before the data so a later change is never missed.
        let sequence = unsafe { GetClipboardSequenceNumber() };
        // SAFETY: plain OLE call on this thread's apartment.
        let data = unsafe { OleGetClipboard() }?;
        if !has_files(&data) {
            return Ok(None);
        }
        // Offered but not read: the clipboard was opened by someone else in between.
        let paths = hdrop_paths(&data).ok_or_else(|| Error::from(CLIPBRD_E_CANT_OPEN))?;
        let cut = read_effect(&data).is_some_and(is_cut);
        Ok(Some(ClipboardFiles {
            paths,
            cut,
            sequence,
        }))
    })
}

/// Empties the clipboard if nothing was put there since `sequence` was read: cut files
/// that were moved are gone, and a second paste must not try them again (Explorer does
/// the same). Returns whether it was emptied.
pub fn clear_if_unchanged(sequence: u32) -> bool {
    let emptied = retry_busy(|| {
        // SAFETY: standard clipboard sequence; opened with no owner, closed below.
        unsafe {
            if GetClipboardSequenceNumber() != sequence {
                return Ok(false);
            }
            if OpenClipboard(None).is_err() {
                return Err(CLIPBRD_E_CANT_OPEN.into());
            }
            let done = GetClipboardSequenceNumber() == sequence && EmptyClipboard().is_ok();
            let _ = CloseClipboard();
            Ok(done)
        }
    });
    emptied.unwrap_or(false)
}

/// Runs `f` again, for a moment, while the clipboard is open in another program: every
/// change to it is followed by clipboard history (Win+V) and clipboard managers opening it
/// to read the change.
fn retry_busy<T>(mut f: impl FnMut() -> Result<T>) -> Result<T> {
    const TRIES: u32 = 10;
    const PAUSE: std::time::Duration = std::time::Duration::from_millis(20);
    let mut tries = 1;
    loop {
        match f() {
            Err(e) if e.code() == CLIPBRD_E_CANT_OPEN && tries < TRIES => {
                tries += 1;
                std::thread::sleep(PAUSE);
            }
            other => return other,
        }
    }
}

fn effect_format() -> FORMATETC {
    FORMATETC {
        // SAFETY: a constant, NUL-terminated format name.
        cfFormat: unsafe { RegisterClipboardFormatW(CFSTR_PREFERREDDROPEFFECT) } as u16,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

/// Stores "Preferred DropEffect" in `data` (the shell's data object takes any format).
fn set_effect(data: &IDataObject, effect: u32) -> Result<()> {
    let fmt = effect_format();
    // SAFETY: a fresh moveable block of a DWORD, written while locked. On success the
    // data object owns it (fRelease); otherwise it is freed here.
    unsafe {
        let mem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, size_of::<u32>())?;
        let p = GlobalLock(mem) as *mut u32;
        if p.is_null() {
            let _ = GlobalFree(Some(mem));
            return Err(windows::core::Error::from_thread());
        }
        p.write_unaligned(effect);
        let _ = GlobalUnlock(mem);
        let medium = STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: windows::Win32::System::Com::STGMEDIUM_0 { hGlobal: mem },
            pUnkForRelease: std::mem::ManuallyDrop::new(None),
        };
        let r = data.SetData(&fmt, &medium, true);
        if r.is_err() {
            let _ = GlobalFree(Some(mem));
        }
        r
    }
}

/// The "Preferred DropEffect" in `data`, if it has one.
fn read_effect(data: &IDataObject) -> Option<u32> {
    let fmt = effect_format();
    // SAFETY: fmt is valid; the medium is released below.
    let mut medium = unsafe { data.GetData(&fmt) }.ok()?;
    let mut effect = None;
    if medium.tymed == TYMED_HGLOBAL.0 as u32 {
        // SAFETY: a TYMED_HGLOBAL medium holds an HGLOBAL, read while locked and only up
        // to its size.
        unsafe {
            let mem = medium.u.hGlobal;
            let p = GlobalLock(mem) as *const u32;
            if !p.is_null() {
                if GlobalSize(mem) >= size_of::<u32>() {
                    effect = Some(p.read_unaligned());
                }
                let _ = GlobalUnlock(mem);
            }
        }
    }
    // SAFETY: the medium came from GetData and is released once.
    unsafe { ReleaseStgMedium(&mut medium) };
    effect
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copied_and_cut_effects() {
        assert!(!is_cut(preferred_effect(false)));
        assert!(is_cut(preferred_effect(true)));
        // Explorer: Ctrl+C writes copy|link, Ctrl+X writes move.
        assert!(!is_cut(DROPEFFECT_COPY.0 | DROPEFFECT_LINK.0));
        assert!(is_cut(DROPEFFECT_MOVE.0));
        // Both offered, or nothing said: a copy.
        assert!(!is_cut(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0));
        assert!(!is_cut(0));
    }

    /// Puts two temporary files on the real clipboard and reads them back. Ignored by
    /// default: it replaces what the user has on the clipboard.
    /// `cargo test -p sc-shell clipboard -- --ignored`
    #[test]
    #[ignore = "replaces the contents of the system clipboard"]
    fn files_roundtrip_through_the_clipboard() {
        let _ole = crate::OleApartment::init().unwrap();
        let dir = std::env::temp_dir().join(format!("sc-clip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.txt");
        let b = dir.join("b c.txt");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let wide =
            |p: &std::path::Path| -> Vec<u16> { p.to_string_lossy().encode_utf16().collect() };
        let paths = vec![wide(&a), wide(&b)];
        for cut in [false, true] {
            put_files(&paths, cut).unwrap();
            let got = files().unwrap().expect("files on the clipboard");
            assert_eq!(got.cut, cut);
            let mut got_paths = got.paths.clone();
            got_paths.sort();
            assert_eq!(got_paths, paths);
            assert!(clear_if_unchanged(got.sequence));
            assert!(files().unwrap().is_none());
        }
        // A change since the read is left alone.
        put_files(&paths, false).unwrap();
        let got = files().unwrap().unwrap();
        put_files(&paths[..1], false).unwrap();
        assert!(!clear_if_unchanged(got.sequence));
        assert_eq!(files().unwrap().unwrap().paths.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
