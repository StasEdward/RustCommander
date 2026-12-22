//! Main menu bar: items, command ids, and dark painting of the bar itself.
//!
//! The bar is a normal Win32 menu, so keyboard access (Alt, F10, mnemonics, arrows)
//! works as usual. Popups turn dark through the app-wide dark mode. The bar has no
//! documented dark style: with the undocumented dark mode active it is painted through
//! the UAH messages (WM_UAHDRAWMENU / WM_UAHDRAWMENUITEM, used the same way by other
//! Win32 editors); otherwise Windows draws its normal light bar.

use crate::cmdbar::{BUTTONS, BarAction};
use crate::commands::{Internal, name_of};
use crate::theme::Theme;
use sc_core::hotkeys::Keymap;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, DT_CENTER, DT_HIDEPREFIX, DT_SINGLELINE, DT_VCENTER, DrawTextW, FillRect,
    GetWindowDC, HDC, HGDIOBJ, OffsetRect, ReleaseDC, RestoreDC, SaveDC, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, ODS_DISABLED, ODS_GRAYED, ODS_HOTLIGHT, ODS_INACTIVE, ODS_NOACCEL, ODS_SELECTED,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, PWSTR, Result};

pub const WM_UAHDRAWMENU: u32 = 0x0091;
pub const WM_UAHDRAWMENUITEM: u32 = 0x0092;

/// Menu command ids. Kept apart from control ids and context-menu ids (those are small).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum Cmd {
    Attributes = 1000,
    Properties,
    CalcSpace,
    Quit,
    SelectGroup,
    UnselectGroup,
    SelectAll,
    UnselectAll,
    InvertSelection,
    SelectSameExt,
    CopyNames,
    CopyPaths,
    Search,
    GoBack,
    GoForward,
    NewTab,
    CloseTab,
    CommandPrompt,
    Desktop,
    SwapPanels,
    TargetEqualsSource,
    SortName,
    SortExt,
    SortDate,
    SortSize,
    SortReverse,
    HiddenFiles,
    Refresh,
    Options,
    DarkMode,
    SaveSettings,
    About,
    CompareFolders,
    SyncFolders,
    CompareFiles,
    ButtonBar,
    EditButtonBar,
    ImportButtonBar,
    SystemFiles,
    CheckUpdates,
    CutToClipboard,
    CopyToClipboard,
    PasteFromClipboard,
    Pack,
    Hotkeys,
}

const ALL: [Cmd; 45] = [
    Cmd::Attributes,
    Cmd::Properties,
    Cmd::CalcSpace,
    Cmd::Quit,
    Cmd::SelectGroup,
    Cmd::UnselectGroup,
    Cmd::SelectAll,
    Cmd::UnselectAll,
    Cmd::InvertSelection,
    Cmd::SelectSameExt,
    Cmd::CopyNames,
    Cmd::CopyPaths,
    Cmd::Search,
    Cmd::GoBack,
    Cmd::GoForward,
    Cmd::NewTab,
    Cmd::CloseTab,
    Cmd::CommandPrompt,
    Cmd::Desktop,
    Cmd::SwapPanels,
    Cmd::TargetEqualsSource,
    Cmd::SortName,
    Cmd::SortExt,
    Cmd::SortDate,
    Cmd::SortSize,
    Cmd::SortReverse,
    Cmd::HiddenFiles,
    Cmd::Refresh,
    Cmd::Options,
    Cmd::DarkMode,
    Cmd::SaveSettings,
    Cmd::About,
    Cmd::CompareFolders,
    Cmd::SyncFolders,
    Cmd::CompareFiles,
    Cmd::ButtonBar,
    Cmd::EditButtonBar,
    Cmd::ImportButtonBar,
    Cmd::SystemFiles,
    Cmd::CheckUpdates,
    Cmd::CutToClipboard,
    Cmd::CopyToClipboard,
    Cmd::PasteFromClipboard,
    Cmd::Pack,
    Cmd::Hotkeys,
];

impl Cmd {
    pub fn from_id(id: u16) -> Option<Cmd> {
        ALL.iter().copied().find(|c| *c as u16 == id)
    }

    pub fn id(self) -> u32 {
        self as u16 as u32
    }
}

enum Item {
    Cmd(Cmd, &'static str),
    Sep,
}
use Item::{Cmd as C, Sep};

/// Menu layout: top-level title and items. `show_keys` adds the shortcuts on the right.
const MENUS: &[(&str, &[Item])] = &[
    (
        "&Files",
        &[
            C(Cmd::Attributes, "Change &Attributes..."),
            C(Cmd::Properties, "&Properties..."),
            C(Cmd::CalcSpace, "Calculate &Occupied Space"),
            C(Cmd::CompareFiles, "Compare by &Content..."),
            C(Cmd::Pack, "Pac&k..."),
            Sep,
            C(Cmd::CutToClipboard, "Cu&t to Clipboard"),
            C(Cmd::CopyToClipboard, "Cop&y to Clipboard"),
            C(Cmd::PasteFromClipboard, "Pa&ste from Clipboard..."),
            Sep,
            C(Cmd::Quit, "&Quit"),
        ],
    ),
    (
        "&Mark",
        &[
            C(Cmd::SelectGroup, "Select &Group..."),
            C(Cmd::UnselectGroup, "&Unselect Group..."),
            C(Cmd::SelectAll, "Select &All"),
            C(Cmd::UnselectAll, "U&nselect All"),
            C(Cmd::InvertSelection, "&Invert Selection"),
            C(Cmd::SelectSameExt, "Select All with Same &Extension"),
            Sep,
            C(Cmd::CopyNames, "&Copy Selected Names to Clipboard"),
            C(Cmd::CopyPaths, "Copy Names with &Path to Clipboard"),
        ],
    ),
    (
        "&Commands",
        &[
            C(Cmd::Search, "&Search..."),
            C(Cmd::GoBack, "Go &Back"),
            C(Cmd::GoForward, "Go &Forward"),
            Sep,
            C(Cmd::NewTab, "New &Tab"),
            C(Cmd::CloseTab, "&Close Tab"),
            Sep,
            C(Cmd::CommandPrompt, "Open Command &Prompt Window"),
            C(Cmd::Desktop, "Open &Desktop Folder"),
            Sep,
            C(Cmd::SwapPanels, "Source <-> Tar&get"),
            C(Cmd::TargetEqualsSource, "Target = Sou&rce"),
            Sep,
            C(Cmd::CompareFolders, "Co&mpare Folders"),
            C(Cmd::SyncFolders, "S&ynchronize Folders..."),
        ],
    ),
    (
        "&Show",
        &[
            C(Cmd::SortName, "Sort by &Name"),
            C(Cmd::SortExt, "Sort by &Extension"),
            C(Cmd::SortDate, "Sort by &Date/Time"),
            C(Cmd::SortSize, "Sort by &Size"),
            C(Cmd::SortReverse, "&Reverse Order"),
            Sep,
            C(Cmd::HiddenFiles, "&Hidden Files"),
            C(Cmd::SystemFiles, "S&ystem Files"),
            C(Cmd::ButtonBar, "B&utton Bar"),
            Sep,
            C(Cmd::Refresh, "Re&fresh"),
        ],
    ),
    (
        "C&onfiguration",
        &[
            C(Cmd::Options, "&Options..."),
            C(Cmd::EditButtonBar, "&Button Bar..."),
            C(
                Cmd::ImportButtonBar,
                "&Import Total Commander Button Bar...",
            ),
            C(Cmd::DarkMode, "&Dark <-> Normal"),
            Sep,
            C(Cmd::SaveSettings, "&Save Settings"),
        ],
    ),
    (
        "&Help",
        &[
            C(Cmd::Hotkeys, "&Keyboard Shortcuts..."),
            C(Cmd::CheckUpdates, "Check for &Updates..."),
            C(Cmd::About, "&About"),
        ],
    ),
];

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// Builds the menu bar. The caller attaches it with SetMenu (the window then owns it).
pub fn build() -> Result<HMENU> {
    // SAFETY: plain menu construction; strings are copied by the menu.
    unsafe {
        let bar = CreateMenu()?;
        for (title, items) in MENUS {
            let popup = CreatePopupMenu()?;
            for item in *items {
                match item {
                    C(cmd, text) => {
                        let t = wide(text);
                        AppendMenuW(popup, MF_STRING, cmd.id() as usize, PCWSTR(t.as_ptr()))?;
                    }
                    Sep => AppendMenuW(popup, MF_SEPARATOR, 0, PCWSTR::null())?,
                }
            }
            let t = wide(title);
            AppendMenuW(bar, MF_POPUP, popup.0 as usize, PCWSTR(t.as_ptr()))?;
        }
        Ok(bar)
    }
}

/// The text of an item with the first key of its command, if it has one, on the right.
fn item_text(text: &str, cmd: Cmd, map: &Keymap) -> String {
    match map.keys(name_of(Internal::Menu(cmd))).first() {
        Some(key) => format!("{text}\t{key}"),
        None if cmd == Cmd::Quit => format!("{text}\tAlt+F4"), // Windows' own
        None => text.to_string(),
    }
}

/// Writes the keys that `map` has into the items of the menu bar.
pub fn show_keys(bar: HMENU, map: &Keymap) {
    for item in MENUS.iter().flat_map(|m| m.1) {
        let C(cmd, text) = item else {
            continue;
        };
        let mut text = wide(&item_text(text, *cmd, map));
        let mii = MENUITEMINFOW {
            cbSize: size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_STRING,
            dwTypeData: PWSTR(text.as_mut_ptr()),
            ..Default::default()
        };
        // SAFETY: valid menu; the menu copies the text, which outlives the call. Finding an
        // item by its command searches the popups too. The check mark stays as it is.
        unsafe {
            let _ = SetMenuItemInfoW(bar, cmd.id(), false, &mii);
        }
    }
}

pub fn set_checked(menu: HMENU, cmd: Cmd, checked: bool) {
    let flags = if checked { MF_CHECKED } else { MF_UNCHECKED };
    // SAFETY: valid menu; by-command lookup also searches the popups.
    unsafe {
        CheckMenuItem(menu, cmd.id(), (MF_BYCOMMAND | flags).0);
    }
}

// ----- commands by name (button bar) ------------------------------------------------------

/// A text of the menus without its mnemonic and dots.
fn plain(text: &str) -> String {
    text.replace('&', "").trim_end_matches("...").to_string()
}

/// The name of a menu command for the button bar: Total Commander's, so that buttons
/// imported from it work as they are.
fn cmd_name(cmd: Cmd) -> &'static str {
    match cmd {
        Cmd::Attributes => "cm_SetAttrib",
        Cmd::Properties => "cm_VersionInfo",
        Cmd::CalcSpace => "cm_GetFileSpace",
        Cmd::Quit => "cm_Exit",
        Cmd::SelectGroup => "cm_SpreadSelection",
        Cmd::UnselectGroup => "cm_ShrinkSelection",
        Cmd::SelectAll => "cm_SelectAll",
        Cmd::UnselectAll => "cm_ClearAll",
        Cmd::InvertSelection => "cm_ExchangeSelection",
        Cmd::SelectSameExt => "cm_SelectCurrentExtension",
        Cmd::CopyNames => "cm_CopyNamesToClip",
        Cmd::CopyPaths => "cm_CopyFullNamesToClip",
        Cmd::Search => "cm_SearchFor",
        Cmd::GoBack => "cm_GotoPreviousDir",
        Cmd::GoForward => "cm_GotoNextDir",
        Cmd::NewTab => "cm_OpenNewTab",
        Cmd::CloseTab => "cm_CloseCurrentTab",
        Cmd::CommandPrompt => "cm_ExecuteDOS",
        Cmd::Desktop => "cm_OpenDesktop",
        Cmd::SwapPanels => "cm_Exchange",
        Cmd::TargetEqualsSource => "cm_MatchSrc",
        Cmd::SortName => "cm_SrcByName",
        Cmd::SortExt => "cm_SrcByExt",
        Cmd::SortDate => "cm_SrcByDateTime",
        Cmd::SortSize => "cm_SrcBySize",
        Cmd::SortReverse => "cm_SrcNegOrder",
        Cmd::HiddenFiles => "cm_SwitchHidSys",
        Cmd::Refresh => "cm_RereadSource",
        Cmd::Options => "cm_Config",
        Cmd::DarkMode => "cm_SwitchDarkmode",
        Cmd::SaveSettings => "cm_ConfigSaveSettings",
        Cmd::About => "cm_About",
        Cmd::CompareFolders => "cm_CompareDirs",
        Cmd::SyncFolders => "cm_FileSync",
        Cmd::CompareFiles => "cm_CompareFilesByContent",
        Cmd::Pack => "cm_PackFiles",
        Cmd::ButtonBar => "cm_VisButtonBar",
        Cmd::EditButtonBar => "cm_ButtonConfig",
        Cmd::ImportButtonBar => "cm_ImportButtonBar",
        Cmd::SystemFiles => "cm_SwitchSystemFiles",
        Cmd::CheckUpdates => "cm_CheckForUpdates",
        Cmd::CutToClipboard => "cm_CutToClipboard",
        Cmd::CopyToClipboard => "cm_CopyToClipboard",
        Cmd::PasteFromClipboard => "cm_PasteFromClipboard",
        Cmd::Hotkeys => "cm_ShowHotkeys",
    }
}

fn key_name(action: BarAction) -> &'static str {
    match action {
        BarAction::View => "cm_List",
        BarAction::Edit => "cm_Edit",
        BarAction::Copy => "cm_Copy",
        BarAction::Move => "cm_RenMov",
        BarAction::NewFolder => "cm_MkDir",
        BarAction::Delete => "cm_Delete",
        BarAction::Cmd => "cm_ExecuteDOS",
        BarAction::PowerShell => "cm_PowerShell",
        BarAction::Exit => "cm_Exit",
    }
}

/// The command a button bar command names (`cm_SearchFor`), in any case.
pub fn internal(name: &str) -> Option<Internal> {
    let menu = ALL
        .iter()
        .find(|c| cmd_name(**c).eq_ignore_ascii_case(name))
        .map(|c| Internal::Menu(*c));
    menu.or_else(|| {
        BUTTONS
            .iter()
            .find(|(_, a)| key_name(*a).eq_ignore_ascii_case(name))
            .map(|(_, a)| Internal::Key(*a))
    })
}

/// A command for a button: its name and its label.
pub type Choice = (&'static str, String);

/// Every command a button can have, in the groups of the menu bar, for a menu to pick from.
pub fn choices() -> Vec<(String, Vec<Choice>)> {
    let keys = BUTTONS
        .iter()
        .filter(|(_, a)| !matches!(a, BarAction::Cmd | BarAction::Exit)) // in the menus
        .map(|(label, a)| (name_of(Internal::Key(*a)), (*label).to_string()))
        .collect();
    let mut out = vec![("Keys".to_string(), keys)];
    for (title, items) in MENUS {
        let cmds = items
            .iter()
            .filter_map(|it| match it {
                C(cmd, text) => Some((name_of(Internal::Menu(*cmd)), plain(text))),
                Sep => None,
            })
            .collect();
        out.push((plain(title), cmds));
    }
    out
}

// ----- dark bar painting (undocumented UAH messages) -----------------------------------

#[repr(C)]
struct UahMenu {
    hmenu: HMENU,
    hdc: HDC,
    flags: u32,
}

#[repr(C)]
struct UahMenuItem {
    position: i32,
    /// UAHMENUITEMMETRICS (a union of size arrays) and UAHMENUPOPUPMETRICS; unused here.
    metrics: [u32; 8],
    popup_metrics: [u32; 5],
}

#[repr(C)]
struct UahDrawMenuItem {
    dis: DRAWITEMSTRUCT,
    um: UahMenu,
    umi: UahMenuItem,
}

fn has(
    state: windows::Win32::UI::Controls::ODS_FLAGS,
    flag: windows::Win32::UI::Controls::ODS_FLAGS,
) -> bool {
    state.0 & flag.0 != 0
}

/// Menu bar rectangle in window coordinates.
fn bar_rect(hwnd: HWND) -> Option<RECT> {
    let mut mbi = MENUBARINFO {
        cbSize: size_of::<MENUBARINFO>() as u32,
        ..Default::default()
    };
    let mut rw = RECT::default();
    // SAFETY: valid HWND and out pointers.
    unsafe {
        GetMenuBarInfo(hwnd, OBJID_MENU, 0, &mut mbi).ok()?;
        GetWindowRect(hwnd, &mut rw).ok()?;
        let mut rc = mbi.rcBar;
        let _ = OffsetRect(&mut rc, -rw.left, -rw.top);
        Some(rc)
    }
}

/// Handles the UAH messages when the dark bar is wanted. Returns None to let Windows draw.
pub fn handle_uah(hwnd: HWND, msg: u32, lparam: LPARAM, theme: &Theme) -> Option<isize> {
    match msg {
        WM_UAHDRAWMENU => {
            // SAFETY: for this message lparam points to a UAHMENU valid during the call.
            let um = unsafe { &*(lparam.0 as *const UahMenu) };
            let rc = bar_rect(hwnd)?;
            // SAFETY: um.hdc is the window DC Windows paints the bar with.
            unsafe {
                FillRect(um.hdc, &rc, theme.brushes.status_bg);
            }
            Some(1)
        }
        WM_UAHDRAWMENUITEM => {
            // SAFETY: for this message lparam points to a UAHDRAWMENUITEM valid during the call.
            let it = unsafe { &*(lparam.0 as *const UahDrawMenuItem) };
            let mut buf = [0u16; 128];
            let mut mii = MENUITEMINFOW {
                cbSize: size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_STRING,
                dwTypeData: PWSTR(buf.as_mut_ptr()),
                cch: (buf.len() - 1) as u32,
                ..Default::default()
            };
            // SAFETY: valid menu handle from Windows; buf outlives the call.
            unsafe {
                GetMenuItemInfoW(it.um.hmenu, it.umi.position as u32, true, &mut mii).ok()?;
            }
            let len = (mii.cch as usize).min(buf.len() - 1);
            let mut text: Vec<u16> = buf[..len].to_vec();
            let state = it.dis.itemState;
            let pal = &theme.palette;
            let (bg, fg) = if has(state, ODS_SELECTED) {
                (Some(theme.brushes.active_bg), pal.active_text)
            } else if has(state, ODS_HOTLIGHT) {
                (Some(theme.brushes.splitter), pal.text)
            } else {
                (None, pal.text)
            };
            let fg =
                if has(state, ODS_INACTIVE) || has(state, ODS_GRAYED) || has(state, ODS_DISABLED) {
                    pal.text_dim
                } else {
                    fg
                };
            let mut format = DT_CENTER | DT_SINGLELINE | DT_VCENTER;
            if has(state, ODS_NOACCEL) {
                format |= DT_HIDEPREFIX;
            }
            let mut rc = it.dis.rcItem;
            // SAFETY: um.hdc is the DC Windows paints the item with; the font selected by
            // Windows (the menu font) is kept. Windows goes on painting the frame with
            // this DC: it gets it back as it was.
            unsafe {
                let saved = SaveDC(it.um.hdc);
                FillRect(it.um.hdc, &rc, bg.unwrap_or(theme.brushes.status_bg));
                SetBkMode(it.um.hdc, TRANSPARENT);
                SetTextColor(it.um.hdc, fg);
                DrawTextW(it.um.hdc, &mut text, &mut rc, format);
                let _ = RestoreDC(it.um.hdc, saved);
            }
            Some(1)
        }
        _ => None,
    }
}

/// Paints over the light line Windows draws between the menu bar and the client area.
/// Call after DefWindowProc for WM_NCPAINT and WM_NCACTIVATE.
pub fn paint_bar_line(hwnd: HWND, theme: &Theme) {
    let mut client = RECT::default();
    let mut rw = RECT::default();
    let mut origin = POINT::default();
    // SAFETY: valid HWND and out pointers; the window DC is released below.
    unsafe {
        if GetClientRect(hwnd, &mut client).is_err() || GetWindowRect(hwnd, &mut rw).is_err() {
            return;
        }
        let _ = ClientToScreen(hwnd, &mut origin);
        let left = origin.x - rw.left;
        let top = origin.y - rw.top;
        let line = RECT {
            left,
            top: top - 1,
            right: left + client.right,
            bottom: top,
        };
        let hdc = GetWindowDC(Some(hwnd));
        if hdc.is_invalid() {
            return;
        }
        let old = SelectObject(hdc, HGDIOBJ(theme.brushes.status_bg.0));
        FillRect(hdc, &line, theme.brushes.status_bg);
        SelectObject(hdc, old);
        ReleaseDC(Some(hwnd), hdc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{self, internal};
    use sc_core::hotkeys::Hotkeys;

    #[test]
    fn ids_roundtrip_and_unique() {
        for (i, c) in ALL.iter().enumerate() {
            assert_eq!(Cmd::from_id(*c as u16), Some(*c));
            assert_eq!(*c as u16, 1000 + i as u16, "ALL must follow the enum order");
        }
        assert_eq!(Cmd::from_id(999), None);
    }

    #[test]
    fn bar_commands_by_name() {
        for c in ALL {
            assert_eq!(
                internal(name_of(Internal::Menu(c))),
                Some(Internal::Menu(c)),
                "{c:?}"
            );
        }
        // The names Total Commander writes differ in case now and then.
        assert_eq!(
            internal("cm_Rereadsource"),
            Some(Internal::Menu(Cmd::Refresh))
        );
        assert_eq!(internal("cm_list"), Some(Internal::Key(BarAction::View)));
        assert_eq!(internal("cm_FtpConnect"), None);
        for (_, cmds) in choices() {
            for (name, label) in cmds {
                assert!(internal(name).is_some(), "{name}");
                assert!(!label.contains(['&', '\t']), "{label}");
            }
        }
    }

    #[test]
    fn items_show_their_key() {
        let map = Keymap::new(commands::defaults(), &Hotkeys::default());
        assert_eq!(item_text("Pac&k...", Cmd::Pack, &map), "Pac&k...\tAlt+F5");
        let text = "Target = Sou&rce";
        assert_eq!(item_text(text, Cmd::TargetEqualsSource, &map), text);
        assert_eq!(item_text("&Quit", Cmd::Quit, &map), "&Quit\tAlt+F4");
    }

    #[test]
    fn every_command_is_in_a_menu() {
        for c in ALL {
            let found = MENUS
                .iter()
                .flat_map(|(_, items)| items.iter())
                .any(|it| matches!(it, C(x, _) if *x == c));
            assert!(found, "{c:?} has no menu item");
        }
    }
}
