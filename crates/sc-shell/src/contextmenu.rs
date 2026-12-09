//! Explorer context menu for items of one folder (IContextMenu, plus IContextMenu2/3
//! message forwarding for owner-drawn and lazily filled submenus such as "Send to").
//!
//! Runs on the UI thread: shell menu handlers expect the thread that owns the window.
//! Building the menu touches the file system through the shell; this is the one place
//! where we accept that on the UI thread, like Explorer does.

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CMF_EXTENDEDVERBS, CMF_NORMAL, CMIC_MASK_PTINVOKE, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX,
    IContextMenu, IContextMenu2, IContextMenu3, IShellFolder, SHBindToParent, SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx,
};
use windows::core::{Interface, PCSTR, PCWSTR, Result};

const CMIC_MASK_UNICODE: u32 = 0x4000;
const ID_FIRST: u32 = 1;
const ID_LAST: u32 = 0x7FFF;

/// Owns absolute PIDLs and frees them on drop.
struct Pidls(Vec<*mut ITEMIDLIST>);

impl Drop for Pidls {
    fn drop(&mut self) {
        for &p in &self.0 {
            // SAFETY: each pointer came from SHParseDisplayName and is freed once.
            unsafe { CoTaskMemFree(Some(p as *const _)) };
        }
    }
}

/// The menu handler that must see WM_INITMENUPOPUP, WM_DRAWITEM, WM_MEASUREITEM and
/// WM_MENUCHAR while the menu is open.
#[derive(Clone)]
pub enum MenuHandler {
    V3(IContextMenu3),
    V2(IContextMenu2),
}

impl MenuHandler {
    /// Forwards a menu message. Returns the result if the handler took it.
    pub fn handle(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        // SAFETY: plain COM calls with the message parameters as received.
        unsafe {
            match self {
                MenuHandler::V3(cm) => {
                    let mut result = LRESULT(0);
                    cm.HandleMenuMsg2(msg, wparam, lparam, Some(&mut result))
                        .ok()
                        .map(|_| result)
                }
                MenuHandler::V2(cm) => cm
                    .HandleMenuMsg(msg, wparam, lparam)
                    .ok()
                    .map(|_| LRESULT(0)),
            }
        }
    }
}

/// Whether every one of `paths` (full display paths) lies in the same folder, compared
/// without regard to case. One menu acts on the items of one folder only.
pub fn one_folder(paths: &[Vec<u16>]) -> bool {
    let parent = |p: &[u16]| {
        let p = p.strip_suffix(&[u16::from(b'\\')]).unwrap_or(p);
        let end = p.iter().rposition(|&c| c == u16::from(b'\\')).unwrap_or(0);
        String::from_utf16_lossy(&p[..end]).to_uppercase()
    };
    let mut parents = paths.iter().map(|p| parent(p));
    let first = parents.next();
    parents.all(|p| Some(p) == first)
}

/// IContextMenu for `paths` (items of one folder; anything else is refused with
/// E_INVALIDARG, as the folder of the first would be given the names of all). The PIDLs
/// are returned too and must outlive the menu's use.
fn context_menu_of(owner: HWND, paths: &[Vec<u16>]) -> Result<(Pidls, IContextMenu)> {
    if !one_folder(paths) {
        return Err(windows::Win32::Foundation::E_INVALIDARG.into());
    }
    let mut pidls = Pidls(Vec::with_capacity(paths.len()));
    for p in paths {
        let wide: Vec<u16> = p.iter().copied().chain(Some(0)).collect();
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        // SAFETY: wide is NUL-terminated; pidl receives an allocation we free in Pidls.
        unsafe { SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut pidl, 0, None) }?;
        pidls.0.push(pidl);
    }
    // All items share one parent folder; bind it from the first item and take the last
    // ID of each item relative to it.
    let mut children: Vec<*const ITEMIDLIST> = Vec::with_capacity(pidls.0.len());
    let mut folder: Option<IShellFolder> = None;
    for &p in &pidls.0 {
        let mut last: *mut ITEMIDLIST = std::ptr::null_mut();
        // SAFETY: p is a valid absolute PIDL; `last` points into it (not allocated).
        let parent: IShellFolder = unsafe { SHBindToParent(p, Some(&mut last)) }?;
        if folder.is_none() {
            folder = Some(parent);
        }
        children.push(last);
    }
    let Some(folder) = folder else {
        return Err(windows::Win32::Foundation::E_INVALIDARG.into());
    };
    // SAFETY: children point into PIDLs that live as long as the returned Pidls.
    let cm: IContextMenu = unsafe { folder.GetUIObjectOf(owner, &children, None) }?;
    Ok((pidls, cm))
}

/// Builds and throws away the context menu for `paths`, so the shell extensions it uses
/// are loaded before the user opens a menu: the first menu of a session otherwise spends
/// about half a second loading them. Call it on a background thread inside an STA; the
/// DLLs and their registration lookups stay cached for the whole process.
pub fn prewarm(paths: &[Vec<u16>]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let (_pidls, cm) = context_menu_of(HWND::default(), paths)?;
    // SAFETY: the menu is destroyed right after; valid id range.
    unsafe {
        let menu = CreatePopupMenu()?;
        let hr = cm.QueryContextMenu(menu, 0, ID_FIRST, ID_LAST, CMF_NORMAL);
        let _ = DestroyMenu(menu);
        hr.ok()
    }
}

/// Shows the context menu for `paths` (full display paths of items in one folder) at the
/// screen point `pt`, and runs the chosen command. `set_handler` is called with the
/// IContextMenu2/3 before the menu opens and with `None` after it closes, so the owner
/// window can forward menu messages. `extended` adds verbs normally shown with Shift.
pub fn show(
    owner: HWND,
    paths: &[Vec<u16>],
    pt: POINT,
    extended: bool,
    set_handler: &dyn Fn(Option<MenuHandler>),
) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let (_pidls, cm) = context_menu_of(owner, paths)?;

    // SAFETY: menu is destroyed below on every path after creation.
    let menu = unsafe { CreatePopupMenu() }?;
    let mut flags = CMF_NORMAL;
    if extended {
        flags |= CMF_EXTENDEDVERBS;
    }
    // SAFETY: valid menu and id range.
    let hr = unsafe { cm.QueryContextMenu(menu, 0, ID_FIRST, ID_LAST, flags) };
    if hr.is_err() {
        // SAFETY: menu was created above.
        unsafe {
            let _ = DestroyMenu(menu);
        }
        return Err(hr.into());
    }

    let handler = cm
        .cast::<IContextMenu3>()
        .map(MenuHandler::V3)
        .or_else(|_| cm.cast::<IContextMenu2>().map(MenuHandler::V2))
        .ok();
    set_handler(handler);
    // SAFETY: valid menu and owner. The modal menu loop re-enters the owner's window
    // procedure, which forwards menu messages to the handler set above.
    let cmd = unsafe {
        TrackPopupMenuEx(
            menu,
            (TPM_RETURNCMD | TPM_RIGHTBUTTON).0,
            pt.x,
            pt.y,
            owner,
            None,
        )
    }
    .0 as u32;
    set_handler(None);

    let result = if cmd >= ID_FIRST {
        let info = CMINVOKECOMMANDINFOEX {
            cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            fMask: CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE,
            hwnd: owner,
            // MAKEINTRESOURCE(offset): the verb is identified by its menu id offset.
            lpVerb: PCSTR((cmd - ID_FIRST) as usize as *const u8),
            lpVerbW: PCWSTR((cmd - ID_FIRST) as usize as *const u16),
            nShow: SW_SHOWNORMAL.0,
            ptInvoke: pt,
            ..Default::default()
        };
        // SAFETY: CMINVOKECOMMANDINFOEX starts with the CMINVOKECOMMANDINFO layout and
        // cbSize tells the handler which one it got.
        unsafe { cm.InvokeCommand(&info as *const _ as *const CMINVOKECOMMANDINFO) }
    } else {
        Ok(())
    };
    // SAFETY: menu was created above.
    unsafe {
        let _ = DestroyMenu(menu);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(paths: &[&str]) -> Vec<Vec<u16>> {
        paths.iter().map(|p| p.encode_utf16().collect()).collect()
    }

    #[test]
    fn items_of_one_folder() {
        assert!(one_folder(&w(&[r"C:\a\x.txt"])));
        assert!(one_folder(&w(&[r"C:\a\x.txt", r"c:\A\y.txt", r"C:\a\sub"])));
        assert!(one_folder(&w(&[r"\\srv\share\x", r"\\SRV\Share\y"])));
    }

    #[test]
    fn items_of_several_folders() {
        // Search results: names relative to the search root, in different folders.
        assert!(!one_folder(&w(&[r"C:\root\a\x.txt", r"C:\root\b\y.txt"])));
        assert!(!one_folder(&w(&[r"C:\root\x.txt", r"C:\root\b\y.txt"])));
        assert!(!one_folder(&w(&[r"C:\a\x.txt", r"D:\a\x.txt"])));
    }

    #[test]
    fn menu_of_several_folders_is_refused() {
        let paths = w(&[r"C:\Windows\notepad.exe", r"C:\Windows\System32\cmd.exe"]);
        let err = context_menu_of(HWND::default(), &paths).err();
        assert_eq!(
            err.map(|e| e.code()),
            Some(windows::Win32::Foundation::E_INVALIDARG)
        );
    }
}
