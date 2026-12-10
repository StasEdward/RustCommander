//! Windows' dialogs for picking a file, a folder or an icon. All are modal to `owner` and
//! run a message loop.

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, IShellItem, PickIconDlg,
    SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::core::PCWSTR;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    File,
    Folder,
}

/// The file or folder the user picked, by its full path. `start` is the folder shown first.
pub fn path(owner: HWND, what: Pick, title: &str, start: Option<&str>) -> Option<String> {
    let title: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
    // SAFETY: plain COM calls on the UI thread's apartment; strings are NUL-terminated and
    // outlive the calls; the returned name is freed once, here.
    unsafe {
        let dlg: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let mut options = dlg.GetOptions().ok()?;
        options.0 |= FOS_FORCEFILESYSTEM.0;
        if what == Pick::Folder {
            options.0 |= FOS_PICKFOLDERS.0;
        }
        dlg.SetOptions(options).ok()?;
        let _ = dlg.SetTitle(PCWSTR(title.as_ptr()));
        if let Some(start) = start {
            let start: Vec<u16> = start.encode_utf16().chain(Some(0)).collect();
            if let Ok(item) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(start.as_ptr()), None)
            {
                let _ = dlg.SetFolder(&item);
            }
        }
        dlg.Show(Some(owner)).ok()?;
        let name = dlg
            .GetResult()
            .ok()?
            .GetDisplayName(SIGDN_FILESYSPATH)
            .ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path
    }
}

/// The icon the user picked, starting from `file` and `index`.
pub fn icon(owner: HWND, file: &str, index: i32) -> Option<(String, i32)> {
    let mut buf = [0u16; 260];
    let wide: Vec<u16> = file.encode_utf16().collect();
    if wide.len() < buf.len() {
        buf[..wide.len()].copy_from_slice(&wide);
    }
    let mut index = index;
    // SAFETY: the buffer is writable for its length and NUL-terminated.
    let ok = unsafe { PickIconDlg(Some(owner), &mut buf, Some(&mut index)) } != 0;
    let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
    (ok && len > 0).then(|| (String::from_utf16_lossy(&buf[..len]), index))
}
