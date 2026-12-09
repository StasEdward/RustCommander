//! System small-icon image list, looked up by extension only.
//!
//! `SHGFI_USEFILEATTRIBUTES` makes the shell answer from the registry (file type
//! associations) without touching the file, so this is safe on the UI thread.
//! Per-file icons (exe, ico, lnk) come in a later milestone, from a worker thread.

use std::collections::HashMap;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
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
        }
    }

    /// Icon index for a file with extension `ext` (no dot; may be empty).
    pub fn for_ext(&mut self, ext: &[u16]) -> i32 {
        if ext.is_empty() {
            return self.file;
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
