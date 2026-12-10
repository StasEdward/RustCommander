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
    CMF_EXTENDEDVERBS, CMF_NORMAL, CMIC_MASK_CONTROL_DOWN, CMIC_MASK_PTINVOKE,
    CMIC_MASK_SHIFT_DOWN, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, IContextMenu, IContextMenu2,
    IContextMenu3, IShellFolder, SHBindToObject, SHBindToParent, SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx,
};
use windows::core::{Interface, PCSTR, PCWSTR, Result};

const CMIC_MASK_UNICODE: u32 = 0x4000;
const ID_FIRST: u32 = 1;
const ID_LAST: u32 = 0x7FFF;
const BACKSLASH: u16 = b'\\' as u16;
const VK_SHIFT: i32 = 0x10;
const VK_CONTROL: i32 = 0x11;

/// Owns PIDLs (absolute or relative to a folder) and frees them on drop.
pub(crate) struct Pidls(pub(crate) Vec<*mut ITEMIDLIST>);

impl Pidls {
    /// Parses `path` (a full display path) from the desktop down and keeps its PIDL.
    pub(crate) fn push_parsed(&mut self, path: &[u16]) -> Result<()> {
        let wide: Vec<u16> = path.iter().copied().chain(Some(0)).collect();
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        // SAFETY: wide is NUL-terminated; pidl receives an allocation freed on drop.
        unsafe { SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut pidl, 0, None) }?;
        self.0.push(pidl);
        Ok(())
    }

    pub(crate) fn as_const(&self) -> Vec<*const ITEMIDLIST> {
        self.0.iter().map(|&p| p as *const _).collect()
    }
}

impl Drop for Pidls {
    fn drop(&mut self) {
        for &p in &self.0 {
            // SAFETY: each pointer came from the shell's task allocator and is freed once.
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

/// The parent folder of `path` (a full display path) as the shell parses it (`C:\` for an
/// item at a drive's root) and the item's name; None for a root or a relative path.
pub(crate) fn split_parent(path: &[u16]) -> Option<(Vec<u16>, &[u16])> {
    let path = path.strip_suffix(&[BACKSLASH]).unwrap_or(path);
    let cut = path.iter().rposition(|&c| c == BACKSLASH)?;
    let (dir, name) = (&path[..cut], &path[cut + 1..]);
    // A drive root ("C:\"), a share root's server ("\\srv") or no folder at all.
    if name.is_empty() || dir.is_empty() || dir.ends_with(&[BACKSLASH]) {
        return None;
    }
    let mut dir = dir.to_vec();
    if dir.len() == 2 && dir[1] == u16::from(b':') {
        dir.push(BACKSLASH); // "C:" alone would be the drive's current folder
    }
    Some((dir, name))
}

/// `fMask` for `InvokeCommand`: Unicode strings, the invoke point, and the keys held
/// when the command was chosen (Shift+Delete deletes for good, for example).
fn invoke_mask(shift: bool, ctrl: bool) -> u32 {
    let mut mask = CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE;
    if shift {
        mask |= CMIC_MASK_SHIFT_DOWN;
    }
    if ctrl {
        mask |= CMIC_MASK_CONTROL_DOWN;
    }
    mask
}

/// True while the key `vk` is down, as of the message being handled.
fn key_down(vk: i32) -> bool {
    // Imported here: the bindings keep GetKeyState behind a feature this crate does not
    // otherwise need.
    windows_core::link!("user32.dll" "system" fn GetKeyState(nvirtkey: i32) -> i16);
    // SAFETY: plain call with a virtual-key code.
    unsafe { GetKeyState(vk) < 0 }
}

/// Items of one folder as the shell sees them: the folder, parsed and bound once, and
/// each item's ID relative to it. Parsing every full path instead walks (and asks the
/// file system about) each folder of the path again for every item.
pub(crate) struct FolderItems {
    pub(crate) folder: IShellFolder,
    /// The folder's absolute ID first, then the items' IDs relative to `folder`.
    ids: Pidls,
}

impl FolderItems {
    /// `paths`: full display paths of items of one folder; anything else is refused with
    /// E_INVALIDARG, as is a drive root (it has no folder to parse).
    pub(crate) fn parse(owner: HWND, paths: &[Vec<u16>]) -> Result<Self> {
        let invalid = || windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG);
        if !one_folder(paths) {
            return Err(invalid());
        }
        let (dir, _) = paths
            .first()
            .and_then(|p| split_parent(p))
            .ok_or_else(invalid)?;
        let mut ids = Pidls(Vec::with_capacity(paths.len() + 1));
        ids.push_parsed(&dir)?;
        // SAFETY: ids.0[0] is a valid absolute PIDL.
        let folder: IShellFolder = unsafe { SHBindToObject(None, ids.0[0], None) }?;
        for p in paths {
            let (_, name) = split_parent(p).ok_or_else(invalid)?;
            let wide: Vec<u16> = name.iter().copied().chain(Some(0)).collect();
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            // SAFETY: wide is NUL-terminated; pidl receives an allocation freed by `ids`;
            // no attributes are asked for.
            unsafe {
                folder.ParseDisplayName(
                    owner,
                    None,
                    PCWSTR(wide.as_ptr()),
                    None,
                    &mut pidl,
                    std::ptr::null_mut(),
                )
            }?;
            ids.0.push(pidl);
        }
        Ok(Self { folder, ids })
    }

    /// The folder's absolute ID, valid while `self` lives.
    pub(crate) fn folder_id(&self) -> *const ITEMIDLIST {
        self.ids.0[0]
    }

    /// The items' IDs relative to the folder, valid while `self` lives.
    pub(crate) fn children(&self) -> Vec<*const ITEMIDLIST> {
        self.ids.as_const().split_off(1)
    }
}

/// IContextMenu for `paths` (items of one folder; anything else is refused with
/// E_INVALIDARG, as the folder of the first would be given the names of all). The PIDLs
/// are returned too and must outlive the menu's use.
fn context_menu_of(owner: HWND, paths: &[Vec<u16>]) -> Result<(Pidls, IContextMenu)> {
    if !one_folder(paths) {
        return Err(windows::Win32::Foundation::E_INVALIDARG.into());
    }
    if let Ok(items) = FolderItems::parse(owner, paths) {
        // SAFETY: the children point into IDs that live as long as the returned Pidls.
        let cm: IContextMenu =
            unsafe { items.folder.GetUIObjectOf(owner, &items.children(), None) }?;
        return Ok((items.ids, cm));
    }
    // No folder to parse (a drive root): every full path, the folder bound from the
    // first item and the last ID of each item taken relative to it.
    let mut pidls = Pidls(Vec::with_capacity(paths.len()));
    for p in paths {
        pidls.push_parsed(p)?;
    }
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
        // The items' folder is the working folder of whatever the command starts.
        let directory: Vec<u16> = split_parent(&paths[0])
            .map(|(dir, _)| dir)
            .unwrap_or_default()
            .into_iter()
            .chain(Some(0))
            .collect();
        let info = CMINVOKECOMMANDINFOEX {
            cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            fMask: invoke_mask(key_down(VK_SHIFT), key_down(VK_CONTROL)),
            hwnd: owner,
            // MAKEINTRESOURCE(offset): the verb is identified by its menu id offset.
            lpVerb: PCSTR((cmd - ID_FIRST) as usize as *const u8),
            lpVerbW: PCWSTR((cmd - ID_FIRST) as usize as *const u16),
            lpDirectoryW: if directory.len() > 1 {
                PCWSTR(directory.as_ptr())
            } else {
                PCWSTR::null()
            },
            nShow: SW_SHOWNORMAL.0,
            ptInvoke: pt,
            ..Default::default()
        };
        // SAFETY: CMINVOKECOMMANDINFOEX starts with the CMINVOKECOMMANDINFO layout and
        // cbSize tells the handler which one it got; `directory` outlives the call.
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

    fn one(p: &str) -> Vec<u16> {
        p.encode_utf16().collect()
    }

    #[test]
    fn parent_and_name_of_a_path() {
        let split = |p: &str| {
            let p = one(p);
            split_parent(&p).map(|(dir, name)| {
                (
                    String::from_utf16_lossy(&dir),
                    String::from_utf16_lossy(name),
                )
            })
        };
        let pair = |a: &str, b: &str| Some((a.to_string(), b.to_string()));
        assert_eq!(split(r"C:\a\x.txt"), pair(r"C:\a", "x.txt"));
        assert_eq!(split(r"C:\x.txt"), pair(r"C:\", "x.txt"));
        assert_eq!(split(r"C:\a\sub\"), pair(r"C:\a", "sub"));
        assert_eq!(split(r"\\srv\share\x"), pair(r"\\srv\share", "x"));
        assert_eq!(split(r"C:\"), None);
        assert_eq!(split("x.txt"), None);
        assert_eq!(split(""), None);
    }

    #[test]
    fn invoke_flags_carry_the_keys() {
        let base = CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE;
        assert_eq!(invoke_mask(false, false), base);
        assert_eq!(invoke_mask(true, false), base | CMIC_MASK_SHIFT_DOWN);
        assert_eq!(invoke_mask(false, true), base | CMIC_MASK_CONTROL_DOWN);
        assert_eq!(
            invoke_mask(true, true),
            base | CMIC_MASK_SHIFT_DOWN | CMIC_MASK_CONTROL_DOWN
        );
    }

    #[test]
    fn a_drive_root_has_its_explorer_menu() {
        // A right click on a drive button: the menu of the drive itself (Properties, ...).
        let _ole = crate::OleApartment::init().unwrap();
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let menu = context_menu_of(HWND::default(), &[one(&format!("{drive}\\"))]);
        assert!(menu.is_ok(), "{:?}", menu.err());
    }

    #[test]
    fn menu_of_items_of_one_folder() {
        let _ole = crate::OleApartment::init().unwrap();
        let dir = std::env::temp_dir().join(format!("sc-cm-one-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), b"x").unwrap();
        let paths: Vec<Vec<u16>> = ["a.txt", "sub"]
            .iter()
            .map(|n| one(&dir.join(n).to_string_lossy()))
            .collect();
        let menu = context_menu_of(HWND::default(), &paths);
        assert!(menu.is_ok(), "{:?}", menu.err());
        drop(menu);
        // The folder is parsed once, each item by name inside it.
        let items = FolderItems::parse(HWND::default(), &paths);
        assert_eq!(items.map(|i| i.children().len()).ok(), Some(2));
        assert!(FolderItems::parse(HWND::default(), &[one(r"C:\")]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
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
