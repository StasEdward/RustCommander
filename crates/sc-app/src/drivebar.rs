//! Drive bar (one button per drive, with the system's drive icons) and the drive info
//! bar (label, free and total space, "\" and ".." buttons) above each panel.
//!
//! Nothing here touches drive media on the UI thread: the drive list comes from
//! GetLogicalDrives/GetDriveTypeW, icons are shell stock icons (no I/O), and label and
//! free space are read on a worker thread.

use crate::theme::Theme;
use sc_core::format::group_thousands;
use std::cell::RefCell;
use std::collections::HashMap;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DrawTextW,
    FillRect, HBRUSH, HDC, SetTextColor,
};
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};
use windows::Win32::UI::Shell::{
    SHGSI_ICON, SHGSI_LARGEICON, SHGSI_SMALLICON, SHGetStockIconInfo, SHSTOCKICONID,
    SHSTOCKICONINFO, SIID_DRIVECD, SIID_DRIVEFIXED, SIID_DRIVENET, SIID_DRIVERAM, SIID_DRIVEREMOVE,
    SIID_MYNETWORK, SIID_SERVER,
};
use windows::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DestroyIcon, DrawIconEx, HICON};
use windows::core::PCWSTR;

/// Bar heights and button sizes in 96-DPI pixels.
pub const DRIVEBAR_HEIGHT: i32 = 26;
pub const INFOBAR_HEIGHT: i32 = 22;
pub const DRIVE_BUTTON_WIDTH: i32 = 40;
pub const NET_BUTTON_WIDTH: i32 = 40;
pub const SSH_BUTTON_WIDTH: i32 = 50;
pub const ADB_BUTTON_WIDTH: i32 = 50;
pub const INFO_BUTTON_WIDTH: i32 = 24;
const ICON_SIZE: i32 = 16;

/// A drive as shown in the bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Drive {
    /// Upper-case letter.
    pub letter: char,
    /// GetDriveTypeW result.
    pub kind: u32,
}

/// Current drives, in letter order. GetDriveTypeW does not touch the media.
pub fn list_drives() -> Vec<Drive> {
    // SAFETY: no preconditions.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u32)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| {
            let letter = char::from(b'A' + i as u8);
            let root: Vec<u16> = format!("{letter}:\\")
                .encode_utf16()
                .chain(Some(0))
                .collect();
            // SAFETY: NUL-terminated root path.
            let kind = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
            Drive { letter, kind }
        })
        .collect()
}

/// One clickable thing in the drive bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveSlot {
    Drive(char),
    /// "\": the network place (its computers, then their shares). No context menu.
    Network,
    /// Servers and consoles: opens a menu. No context menu.
    Ssh,
    /// Android devices (files and consoles through ADB): opens a menu. No context menu.
    Adb,
}

/// Button cells of a drive bar: drives first, then the network and ssh buttons. Cells that
/// do not fit in `bar` are left out.
pub fn layout(bar: RECT, drives: &[Drive], dpi: u32) -> Vec<(DriveSlot, RECT)> {
    let s = |v: i32| crate::util::scale(v, dpi);
    let mut out = Vec::with_capacity(drives.len() + 2);
    let mut x = bar.left + s(2);
    let slots = drives
        .iter()
        .map(|d| (DriveSlot::Drive(d.letter), s(DRIVE_BUTTON_WIDTH)))
        .chain([
            (DriveSlot::Network, s(NET_BUTTON_WIDTH)),
            (DriveSlot::Ssh, s(SSH_BUTTON_WIDTH)),
            (DriveSlot::Adb, s(ADB_BUTTON_WIDTH)),
        ]);
    for (slot, w) in slots {
        if x + w > bar.right {
            break;
        }
        out.push((
            slot,
            RECT {
                left: x,
                top: bar.top + s(2),
                right: x + w,
                bottom: bar.bottom - s(2),
            },
        ));
        x += w + s(2);
    }
    out
}

fn stock_id(kind: u32) -> SHSTOCKICONID {
    match kind {
        2 => SIID_DRIVEREMOVE,
        4 => SIID_DRIVENET,
        5 => SIID_DRIVECD,
        6 => SIID_DRIVERAM,
        _ => SIID_DRIVEFIXED,
    }
}

/// Stock shell icons, loaded once per (icon, size) and freed on drop.
#[derive(Default)]
pub struct IconCache {
    icons: RefCell<HashMap<(i32, bool), HICON>>,
}

impl IconCache {
    pub fn get(&self, id: SHSTOCKICONID, large: bool) -> Option<HICON> {
        if let Some(h) = self.icons.borrow().get(&(id.0, large)) {
            return Some(*h);
        }
        let mut info = SHSTOCKICONINFO {
            cbSize: size_of::<SHSTOCKICONINFO>() as u32,
            ..Default::default()
        };
        let size = if large {
            SHGSI_LARGEICON
        } else {
            SHGSI_SMALLICON
        };
        // SAFETY: info is sized correctly; the icon is destroyed in Drop.
        unsafe { SHGetStockIconInfo(id, SHGSI_ICON | size, &mut info) }.ok()?;
        if info.hIcon.is_invalid() {
            return None;
        }
        self.icons.borrow_mut().insert((id.0, large), info.hIcon);
        Some(info.hIcon)
    }
}

impl Drop for IconCache {
    fn drop(&mut self) {
        for h in self.icons.borrow().values() {
            // SAFETY: icons created by SHGetStockIconInfo with SHGSI_ICON are ours to destroy.
            unsafe {
                let _ = DestroyIcon(*h);
            }
        }
    }
}

fn draw(hdc: HDC, text: &str, rc: &RECT, format: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT) {
    // DrawTextW with an empty buffer gets a dangling pointer from an empty Vec; skip it.
    if text.is_empty() {
        return;
    }
    let mut buf: Vec<u16> = text.encode_utf16().collect();
    let mut rc = *rc;
    // SAFETY: valid DC and buffers.
    unsafe {
        DrawTextW(
            hdc,
            &mut buf,
            &mut rc,
            format | DT_SINGLELINE | DT_NOPREFIX | DT_VCENTER,
        );
    }
}

/// Paints a drive bar. `current` is the drive of the panel's folder (None for UNC
/// paths, where the network button is shown pressed); `hot` is the slot under the mouse.
/// The caller has selected the UI font and a transparent background mode.
#[allow(clippy::too_many_arguments)]
pub fn paint_drive_bar(
    hdc: HDC,
    bar: RECT,
    drives: &[Drive],
    current: Option<DriveSlot>,
    hot: Option<DriveSlot>,
    theme: &Theme,
    icons: &IconCache,
) {
    let s = |v: i32| crate::util::scale(v, theme.dpi);
    let b = &theme.brushes;
    let pal = &theme.palette;
    let icon = s(ICON_SIZE);
    let large = icon > 20;
    // SAFETY: valid paint DC; brushes and icons outlive the call.
    unsafe {
        FillRect(hdc, &bar, b.status_bg);
        for (slot, rc) in layout(bar, drives, theme.dpi) {
            let bg: Option<HBRUSH> = if Some(slot) == current {
                Some(b.splitter)
            } else if Some(slot) == hot {
                Some(b.panel_bg)
            } else {
                None
            };
            if let Some(bg) = bg {
                FillRect(hdc, &rc, bg);
            }
            let (id, label) = match slot {
                DriveSlot::Drive(l) => {
                    let kind = drives.iter().find(|d| d.letter == l).map_or(3, |d| d.kind);
                    (stock_id(kind), l.to_ascii_lowercase().to_string())
                }
                DriveSlot::Network => (SIID_MYNETWORK, "\\".to_string()),
                DriveSlot::Ssh => (SIID_SERVER, "ssh".to_string()),
                DriveSlot::Adb => (SIID_DRIVEREMOVE, "adb".to_string()),
            };
            let x = rc.left + s(3);
            let y = rc.top + (rc.bottom - rc.top - icon) / 2;
            if let Some(h) = icons.get(id, large) {
                let _ = DrawIconEx(hdc, x, y, h, icon, icon, 0, None, DI_NORMAL);
            }
            SetTextColor(hdc, pal.text);
            let text_rc = RECT {
                left: x + icon + s(3),
                ..rc
            };
            draw(hdc, &label, &text_rc, DT_LEFT);
        }
    }
}

/// Label and space of the volume a panel shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveInfo {
    /// Root the values belong to, as passed to the APIs (`C:\`, `\\srv\share\`).
    pub root: String,
    pub label: String,
    pub free: u64,
    pub total: u64,
}

/// Reads label and space; may block (network, optical media), so call it off the UI thread.
pub fn query(root: &str) -> Option<DriveInfo> {
    let root_w: Vec<u16> = root.encode_utf16().chain(Some(0)).collect();
    let mut label = [0u16; 261];
    let (mut free, mut total) = (0u64, 0u64);
    // SAFETY: NUL-terminated root; out buffers are valid. A failing label query (no
    // media, access denied) leaves the label empty.
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(root_w.as_ptr()),
            Some(&mut free),
            Some(&mut total),
            None,
        )
        .ok()?;
        let _ = GetVolumeInformationW(
            PCWSTR(root_w.as_ptr()),
            Some(&mut label),
            None,
            None,
            None,
            None,
        );
    }
    let len = label.iter().position(|&c| c == 0).unwrap_or(0);
    Some(DriveInfo {
        root: root.to_string(),
        label: String::from_utf16_lossy(&label[..len]),
        free,
        total,
    })
}

/// "[data]  455 327 636 k of 976 759 804 k free" (the label part only if there is one).
pub fn info_text(info: &DriveInfo) -> String {
    let kb = |v: u64| group_thousands(v / 1024);
    let space = format!("{} k of {} k free", kb(info.free), kb(info.total));
    if info.label.is_empty() {
        space
    } else {
        format!("[{}]  {space}", info.label)
    }
}

/// Info bar cells: text area, "\" button, ".." button.
pub fn info_layout(bar: RECT, dpi: u32) -> (RECT, RECT, RECT) {
    let w = crate::util::scale(INFO_BUTTON_WIDTH, dpi);
    let up = RECT {
        left: bar.right - w,
        ..bar
    };
    let root = RECT {
        left: up.left - w,
        right: up.left,
        ..bar
    };
    let text = RECT {
        right: root.left,
        ..bar
    };
    (text, root, up)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InfoButton {
    Root,
    Up,
}

/// Paints an info bar with `text` and the "\" / ".." buttons.
pub fn paint_info_bar(hdc: HDC, bar: RECT, text: &str, hot: Option<InfoButton>, theme: &Theme) {
    let s = |v: i32| crate::util::scale(v, theme.dpi);
    let b = &theme.brushes;
    let pal = &theme.palette;
    let (text_rc, root, up) = info_layout(bar, theme.dpi);
    // SAFETY: valid paint DC; brushes outlive the call.
    unsafe {
        FillRect(hdc, &bar, b.status_bg);
        SetTextColor(hdc, pal.text_dim);
        let rc = RECT {
            left: text_rc.left + s(6),
            right: text_rc.right - s(4),
            ..text_rc
        };
        draw(hdc, text, &rc, DT_LEFT | DT_END_ELLIPSIS);
        for (btn, rc, label) in [(InfoButton::Root, root, "\\"), (InfoButton::Up, up, "..")] {
            if hot == Some(btn) {
                FillRect(hdc, &rc, b.splitter);
            }
            let sep = RECT {
                left: rc.left,
                right: rc.left + 1,
                top: rc.top + s(4),
                bottom: rc.bottom - s(4),
            };
            FillRect(hdc, &sep, b.splitter);
            SetTextColor(hdc, pal.text);
            draw(hdc, label, &rc, DT_CENTER);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_text_formats() {
        let mut i = DriveInfo {
            root: "D:\\".into(),
            label: "data".into(),
            free: 1024 * 1_234_567,
            total: 1024 * 9_999_999,
        };
        let t = info_text(&i);
        assert!(t.starts_with("[data]"), "{t}");
        assert!(t.ends_with(" k free"), "{t}");
        i.label.clear();
        assert!(!info_text(&i).contains('['));
    }

    #[test]
    fn layout_clips_and_ends_with_adb() {
        let drives: Vec<Drive> = "CDEFG"
            .chars()
            .map(|letter| Drive { letter, kind: 3 })
            .collect();
        let bar = RECT {
            left: 0,
            top: 0,
            right: 1000,
            bottom: 26,
        };
        let cells = layout(bar, &drives, 96);
        assert_eq!(cells.len(), 8);
        assert_eq!(cells[5].0, DriveSlot::Network);
        assert_eq!(cells[6].0, DriveSlot::Ssh);
        assert_eq!(cells[7].0, DriveSlot::Adb);
        let narrow = RECT { right: 90, ..bar };
        assert_eq!(layout(narrow, &drives, 96).len(), 2);
    }
}
