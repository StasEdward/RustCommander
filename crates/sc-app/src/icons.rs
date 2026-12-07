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
    by_ext: HashMap<Vec<u16>, i32>,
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
            by_ext: HashMap::new(),
        }
    }

    /// Icon index for a file with extension `ext` (no dot; may be empty).
    pub fn for_ext(&mut self, ext: &[u16]) -> i32 {
        if ext.is_empty() {
            return self.file;
        }
        let key: Vec<u16> = ext.iter().map(|&c| sc_core::sort::fold(c) as u16).collect();
        if let Some(&i) = self.by_ext.get(&key) {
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
