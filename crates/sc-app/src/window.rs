//! Main window: two file panels, splitter, path bars, status lines; message loop,
//! theme and DPI changes.
//!
//! Threading rule: this thread never touches the disk for listings. Directory reads run
//! on worker threads (sc_core::listing) and come back through a channel, woken by
//! WM_APP_LISTING.
//!
//! Re-entrancy rule: Win32 calls such as SendMessage, SetWindowPos or TrackPopupMenu
//! dispatch messages back into our window procedures synchronously. The window state
//! is therefore only ever reached through a shared reference (`&MainWindow`), all
//! mutable parts sit in `Cell`/`RefCell`, and no `RefCell` borrow is held across a call
//! that can re-enter. Handlers that run re-entrantly (list view notifications) use
//! `try_borrow` and fall back to harmless defaults instead of panicking.

mod bar;
mod clipboard;
mod config;
mod console;
mod drag;
mod multirename;
mod pack;
mod server;
mod updates;

use crate::archive_temp;
use crate::bar_dialog;
use crate::caption;
use crate::cmdbar::{self, BUTTONS, BarAction};
use crate::commands::{self, Internal, ListCmd};
use crate::copy_dialog::{self, folder_text};
use crate::copy_window;
use crate::crash;
use crate::darkmode::{self, DarkMode, TitleBarStatus, UndocStatus};
use crate::dialog::{self, DialogColors};
use crate::drivebar::{self, Drive, DriveInfo, DriveSlot, IconCache, InfoButton};
use crate::edit_session::{self, Exit, Session, State as EditState};
use crate::filecompare;
use crate::icons::Icons;
use crate::inline_edit;
use crate::listscroll;
use crate::listview::{self, COL_ATTR, COL_DATE, COL_EXT, COL_NAME, COL_SIZE};
use crate::menu::{self, Cmd};
use crate::programs;
use crate::search::{self, Feed, WM_APP_SEARCH_FEED, WM_APP_SEARCH_GOTO};
use crate::tabs;
use crate::terminal::{self, Terminal};
use crate::theme::Theme;
use crate::util::{
    CellText, app_icons, copy_str, copy_text, hiword, loword, scale, shell_path_problem, wide,
};
use crate::viewer;
use sc_core::command::{self, Command};
use sc_core::compare::{CmpState, TreeDiff, compare_level, diff_tree, dirs_same, pending_pairs};
use sc_core::copy::{
    self as copy, JobEvent, JobQueue, JobSpec, JobState, Kind, OverwriteMode, Summary, Target,
    names,
};
use sc_core::dirsize::{SizeEvent, SizeRequest, spawn_sizes};
use sc_core::entry::Entry;
use sc_core::format::{group_thousands, short_size};
use sc_core::hotkeys::{Chord, Found, Keymap};
use sc_core::listing::{ListEvent, ListRequest, spawn_listing};
use sc_core::mask::MaskSet;
use sc_core::panel::{PanelModel, Row};
use sc_core::path::{NetLevel, WPath};
use sc_core::portable::{self, LocationKind, SettingsLocation};
use sc_core::settings::{
    PanelSession, Settings, TabSession, ThemeMode, WindowPlacement, push_copy_history,
};
use sc_core::sort::{self, SortKey, SortSpec, starts_with_ignore_case};
use sc_core::watcher::{self, Pace, Watcher};
use sc_shell::contextmenu::{self, MenuHandler};
use sc_shell::fileop::{self, FileOp, OpOutcome};
use sc_shell::{ComApartment, OleApartment};
use std::cell::{Cell, Ref, RefCell, RefMut};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC,
    DRAW_TEXT_FORMAT, DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX,
    DT_PATH_ELLIPSIS, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW,
    EndPaint, FillRect, GetDC, GetMonitorInfoW, HBRUSH, HDC, HGDIOBJ, InvalidateRect,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, PAINTSTRUCT, RDW_ALLCHILDREN,
    RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RedrawWindow, ReleaseDC, SRCCOPY, ScreenToClient,
    SelectObject, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT, UpdateWindow,
};
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows::Win32::UI::Controls::{
    CDDS_ITEMPOSTPAINT, CDDS_ITEMPREPAINT, CDDS_POSTPAINT, CDDS_PREPAINT, CDRF_NOTIFYITEMDRAW,
    CDRF_NOTIFYPOSTPAINT, CDRF_SKIPDEFAULT, HDN_BEGINTRACKA, HDN_BEGINTRACKW, HDN_DIVIDERDBLCLICKA,
    HDN_DIVIDERDBLCLICKW, ICC_BAR_CLASSES, ICC_LISTVIEW_CLASSES, ICC_PROGRESS_CLASS,
    ICC_STANDARD_CLASSES, ICC_TAB_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVIF_IMAGE,
    LVIF_STATE, LVIF_TEXT, LVIS_CUT, LVITEMW, LVN_BEGINDRAG, LVN_COLUMNCLICK, LVN_GETDISPINFOW,
    LVN_ODFINDITEMW, NM_CUSTOMDRAW, NM_DBLCLK, NM_SETFOCUS, NMCUSTOMDRAW, NMHDR, NMHEADERW,
    NMITEMACTIVATE, NMLISTVIEW, NMLVCUSTOMDRAW, NMLVDISPINFOW, NMLVFINDITEMW, TCN_SELCHANGE,
    WM_MOUSELEAVE,
};
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, AreDpiAwarenessContextsEqual,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, GetDpiForWindow,
    GetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetDoubleClickTime, GetFocus, GetKeyState, GetKeyboardState, ReleaseCapture, SetCapture,
    SetFocus, TME_LEAVE, TRACKMOUSEEVENT, ToUnicode, TrackMouseEvent, VIRTUAL_KEY, VK_ADD, VK_BACK,
    VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_F1, VK_F10, VK_F24, VK_INSERT, VK_LCONTROL, VK_LMENU,
    VK_MENU, VK_RCONTROL, VK_RETURN, VK_RMENU, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::{
    DLLVERSIONINFO, DefSubclassProc, RemoveWindowSubclass, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC,
    SHELLEXECUTEINFOW, SetWindowSubclass, ShellExecuteExW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HRESULT, PCWSTR, Result, s, w};

/// Sent to the main window after the theme changed.
pub const WM_APP_THEMECHANGED: u32 = WM_APP + 1;
/// Posted by listing workers: drain the listing channel.
const WM_APP_LISTING: u32 = WM_APP + 2;
/// Posted when a theme change arrived while the theme was in use: rebuild it later.
const WM_APP_RETHEME: u32 = WM_APP + 3;
/// Posted when a file operation has finished: drain the operation channel.
const WM_APP_FILEOP_DONE: u32 = WM_APP + 4;
/// The files of a search results tab were checked again (see `refresh_feed`).
const WM_APP_FEED_RESTAT: u32 = WM_APP + 14;
/// Posted by a directory watcher: wparam = panel, lparam = watcher id.
const WM_APP_DIRCHANGED: u32 = WM_APP + 5;
/// The worker that asks the shell about special folders has answers (`Icons::take_answers`).
const WM_APP_FOLDER_ICONS: u32 = WM_APP + 16;
/// A save of the settings on the saving thread failed (`MainWindow::save_failure`).
const WM_APP_SETTINGS_FAILED: u32 = WM_APP + 17;
/// Folder size results are waiting in `size_rx`.
const WM_APP_DIRSIZE: u32 = WM_APP + 6;
/// Drive label/space results are waiting in `info_rx`.
const WM_APP_DRIVEINFO: u32 = WM_APP + 7;
/// The in-place rename box finished: wparam 1 = accept, 0 = cancel; lparam = the box.
const WM_APP_INLINE_END: u32 = WM_APP + 8;
/// Copy job events are waiting in `job_rx`.
const WM_APP_COPY_EVENT: u32 = WM_APP + 9;
/// A file opened from an archive has been extracted (see `archive_temp`).
const WM_APP_EXTRACTED: u32 = WM_APP + 10;
/// The editor of a file edited from an archive ended, or its Done box was closed (wparam:
/// session id; lparam: `edit_session::Exit`).
const WM_APP_EDIT_DONE: u32 = WM_APP + 11;
/// Folder compare / synchronization results are waiting in `cmp_rx`.
const WM_APP_COMPARE: u32 = WM_APP + 12;
/// The devices of the ADB server (asked on a thread) are waiting in `adb_rx`.
const WM_APP_ADB: u32 = WM_APP + 18;
/// List view timers (ids chosen not to clash with the control's own).
const TIMER_LONG_PRESS: usize = 0x5C01;
const TIMER_SLOW_CLICK: usize = 0x5C02;
/// Main window timer: load the shell's context menu handlers in the background.
const TIMER_PREWARM_MENU: usize = 0x5C03;
/// After the first screen is up and the first listings had time to finish.
const PREWARM_MENU_DELAY_MS: u32 = 600;
/// Holding the right button this long opens the context menu instead of marking.
const LONG_PRESS_MS: u32 = 500;
/// WM_DEVICECHANGE events that add or remove a volume.
const DBT_DEVICEARRIVAL: usize = 0x8000;
const DBT_DEVICEREMOVECOMPLETE: usize = 0x8004;

const CLASS_NAME: PCWSTR = w!("RustCommander.Main");
const APP_TITLE: PCWSTR = w!("Rust Commander");

/// Initial and minimum client sizes in 96-DPI pixels.
const INITIAL_SIZE: (i32, i32) = (1100, 700);
const MIN_SIZE: (i32, i32) = (640, 400);
const SPLITTER_WIDTH: i32 = 5;
const PATHBAR_HEIGHT: i32 = 26;
const FOOTER_HEIGHT: i32 = 22;
const TEXT_PADDING: i32 = 6;
/// Side of the × on a console's tab (96 DPI).
const TAB_CLOSE_SIZE: i32 = 16;
const MIN_PANEL_WIDTH: i32 = 200;

const PANELS: usize = 2;
const TAB_ID_BASE: usize = 200;
const TAB_STRIP_HEIGHT: i32 = 26;
const MAX_HISTORY: usize = 100;
const LIST_ID_BASE: usize = 100;
const CMD_COMBO_ID: usize = 300;
const CDRF_DEFAULT: isize = 0;

/// A navigation that has been requested but has not produced its first result yet.
/// Until then the panel keeps showing the previous directory (no blank flash, and
/// How a navigation should behave once results arrive.
#[derive(Default)]
struct NavOpts {
    /// Put the cursor on this name once it shows up.
    focus: Option<Vec<u16>>,
    /// Refresh of the folder already shown: swap only when complete, keep scroll.
    quiet: bool,
    /// If the folder no longer exists, go to the nearest existing parent.
    climb_on_fail: bool,
    /// Cursor row to keep if the focused name disappeared.
    fallback_row: Option<usize>,
    /// Back/forward: the history slot this navigation goes to (no new entry).
    history_index: Option<usize>,
    /// First visible row to restore when the load is done (session restore).
    scroll_top: Option<usize>,
    /// Refresh: restore the marks and the cursor's name as they are when the new listing
    /// is swapped in, not as they were when the refresh started (see `restore_after`).
    keep_live: bool,
    /// Refresh: mark these names instead of the ones marked now.
    marks: Option<NameSet>,
}

/// A navigation that has been requested but has not produced its first result yet.
/// Until then the panel keeps showing the previous directory (no blank flash, and
/// an error leaves the user where they were).
struct Pending {
    path: WPath,
    /// Set when `path` points into an archive.
    archive: Option<ArchiveLoc>,
    /// Filled by the archive listing with the index it used.
    index_slot: IndexSlot,
    opts: NavOpts,
    /// Entries collected so far (quiet refresh only).
    entries: Vec<Entry>,
}

/// Where an archive listing leaves the index it read, for the tab to keep.
type IndexSlot = Arc<std::sync::Mutex<Option<Arc<sc_core::archive::ArchiveIndex>>>>;

/// Passwords of archives, by archive path, kept while a tab shows the archive.
#[derive(Default)]
struct Passwords(HashMap<WPath, sc_core::archive::Password>);

/// Every volume of a RAR set shares one password (keyed by the set's first volume).
impl Passwords {
    fn get(&self, archive: &WPath) -> Option<sc_core::archive::Password> {
        self.0.get(&sc_core::archive::set_key(archive)).cloned()
    }

    fn set(&mut self, archive: WPath, password: sc_core::archive::Password) {
        self.0.insert(sc_core::archive::set_key(&archive), password);
    }

    fn forget(&mut self, archive: &WPath) {
        self.0.remove(&sc_core::archive::set_key(archive));
    }

    /// Forgets the passwords of archives not in `shown`; returns those archives (as set
    /// keys).
    fn prune(&mut self, shown: &[WPath]) -> Vec<WPath> {
        let shown: Vec<WPath> = shown.iter().map(sc_core::archive::set_key).collect();
        let gone: Vec<WPath> = self
            .0
            .keys()
            .filter(|a| !shown.contains(a))
            .cloned()
            .collect();
        for a in &gone {
            self.0.remove(a);
        }
        gone
    }
}

/// `loc.inner` joined with `name` (`\`-separated inner path).
fn inner_join(loc: &ArchiveLoc, name: &[u16]) -> String {
    let mut inner = String::from_utf16_lossy(&loc.inner);
    if !inner.is_empty() {
        inner.push('\\');
    }
    inner.push_str(&String::from_utf16_lossy(name));
    inner
}

/// Why an archive cannot be changed: RAR, unless it is not `read` yet.
fn not_writable(read: bool) -> &'static str {
    if read {
        "RAR archives are read-only"
    } else {
        "The archive is still being read"
    }
}

/// F8 inside an archive: folders go with everything below them.
fn archive_changes_for_delete(
    loc: &ArchiveLoc,
    names: &[Vec<u16>],
    index: &sc_core::archive::ArchiveIndex,
) -> Vec<sc_core::archive::change::Change> {
    use sc_core::archive::change::Change;
    names
        .iter()
        .map(|n| {
            let inner = inner_join(loc, n);
            let w: Vec<u16> = inner.encode_utf16().collect();
            if index.get(&w).is_some_and(|e| e.entry.is_dir()) {
                Change::DeleteTree {
                    inner,
                    keep_special: false,
                }
            } else {
                Change::Delete { inner }
            }
        })
        .collect()
}

/// Rename inside an archive (a folder renames everything below it).
fn rename_change(
    loc: &ArchiveLoc,
    old: &[u16],
    new: &str,
    is_dir: bool,
) -> sc_core::archive::change::Change {
    use sc_core::archive::change::Change;
    let from = inner_join(loc, old);
    let to = inner_join(loc, &new.encode_utf16().collect::<Vec<u16>>());
    if is_dir {
        Change::RenameTree { from, to }
    } else {
        Change::Rename { from, to }
    }
}

/// Renaming `old` to `new` in the archive folder `loc` would land on another entry (names
/// match case-insensitively, as in the panel); a change of case of `old` itself is fine.
fn archive_rename_clash(
    loc: &ArchiveLoc,
    ix: &sc_core::archive::ArchiveIndex,
    old: &[u16],
    new: &str,
) -> bool {
    let same_entry = String::from_utf16_lossy(old).to_uppercase() == new.to_uppercase();
    let target: Vec<u16> = inner_join(loc, &new.encode_utf16().collect::<Vec<u16>>())
        .encode_utf16()
        .collect();
    !same_entry && ix.get(&target).is_some()
}

/// What a tab inside an archive is saved as: inside an archive with encrypted names, the
/// archive's folder with the cursor on it (no inner name reaches the INI); else the path
/// itself with the archive keys.
fn session_path_for(
    loc: &ArchiveLoc,
    headers_encrypted: bool,
    inner_path: &WPath,
) -> (WPath, Option<String>, Option<(String, String)>) {
    if headers_encrypted && let Some((folder, name)) = loc.archive.parent() {
        return (folder, Some(String::from_utf16_lossy(&name)), None);
    }
    (
        inner_path.clone(),
        None,
        Some((
            loc.archive.to_string(),
            String::from_utf16_lossy(&loc.inner),
        )),
    )
}

/// A place inside an archive: the archive file and the path inside it ("" = its root).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ArchiveLoc {
    archive: WPath,
    inner: Vec<u16>,
}

/// What to do with a file once it is extracted from an archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenKind {
    Run,
    View,
    Edit,
}

/// A finished temp extraction: panel, what to do, the file (or HRESULT), the entry name.
struct Extracted {
    panel: usize,
    /// Matches `Opening::token` while the request is still the panel's current one.
    token: u64,
    kind: OpenKind,
    result: std::result::Result<WPath, i32>,
    name: Vec<u16>,
    /// The entry's path inside the archive, to start again with a password.
    inner: Vec<u16>,
}

/// The cancel flag of a tab's archive listing: a new listing (or closing the tab) cancels
/// the read still running for the previous one, so an abandoned index build of a big
/// tar.xz on a share does not keep reading.
#[derive(Default)]
struct ListingCancel(Arc<std::sync::atomic::AtomicBool>);

impl ListingCancel {
    fn renew(&mut self) -> Arc<std::sync::atomic::AtomicBool> {
        self.0.store(true, Ordering::SeqCst);
        self.0 = Arc::default();
        self.0.clone()
    }
}

impl Drop for ListingCancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// The open-from-archive request a panel is waiting for (one at a time).
struct Opening {
    token: u64,
    /// The tab's listing generation when it started: a result for a tab that has moved
    /// on since (navigated, refreshed) is dropped.
    generation: u64,
    ctl: Arc<sc_core::copy::file::Control>,
}

/// HRESULT_FROM_WIN32(ERROR_PATH_NOT_FOUND): a folder the archive does not have.
const E_PATH_NOT_FOUND: i32 = 0x8007_0003_u32 as i32;

#[derive(Default, Clone, Copy)]
struct PanelRects {
    drivebar: RECT,
    infobar: RECT,
    tab_strip: RECT,
    pathbar: RECT,
    list: RECT,
    footer: RECT,
}

/// Mutable listing state of one panel. Lives in a `RefCell`; see the module docs.
struct TabState {
    model: PanelModel,
    generation: u64,
    current: Arc<AtomicU64>,
    pending: Option<Pending>,
    loading: bool,
    focus_after_load: Option<Vec<u16>>,
    marks_after_load: Option<HashSet<Box<[u16]>>>,
    error: Option<String>,
    watcher: Option<Watcher>,
    /// Id of the active watcher; notifications from older watchers are ignored.
    watch_id: u64,
    /// A change arrived while a listing was running: refresh again when it is done.
    refresh_again: bool,
    /// Not loaded yet (restored or new tab): list this when the tab is first shown.
    lazy: Option<(WPath, NavOpts)>,
    /// The folder changed (or a load was interrupted) while the tab was in background.
    needs_refresh: bool,
    /// Cursor and scroll position while the tab is in background.
    saved_cursor: Option<Vec<u16>>,
    saved_row: Option<usize>,
    saved_top: usize,
    /// First visible row to restore once the current load is done.
    top_after_load: Option<usize>,
    /// Visited folders with the cursor name at the time we left them.
    history: Vec<(WPath, Option<Vec<u16>>)>,
    hist_pos: usize,
    /// Search results shown in this tab (title); names are relative to the model path.
    /// Such a tab is not watched and is not re-listed from disk.
    feed: Option<String>,
    /// Ctrl+S: typed characters go to the quick filter.
    filter_mode: bool,
    /// Folder sizes are being calculated (they are kept in the model).
    sizing: bool,
    /// The running calculation is of every folder (Alt+Shift+Enter): re-sort at its end.
    resort_after_sizes: bool,
    /// Folder compare (Shift+F2): how each entry compares with the other panel.
    cmp: Option<HashMap<Box<[u16]>, CmpState>>,
    /// The tab shows the inside of an archive (read-only; no watcher).
    archive: Option<ArchiveLoc>,
    /// The index the archive listing used (encrypted flags, names encrypted, volumes).
    archive_index: Option<Arc<sc_core::archive::ArchiveIndex>>,
    listing_cancel: ListingCancel,
    /// The tab is a console (see `console`): nothing is listed in it, and `lazy` only says
    /// which folder it is about.
    terminal: Option<Terminal>,
}

impl TabState {
    fn new() -> Self {
        Self {
            model: PanelModel::new(SortSpec::default()),
            generation: 0,
            current: Arc::new(AtomicU64::new(0)),
            pending: None,
            loading: false,
            focus_after_load: None,
            marks_after_load: None,
            error: None,
            watcher: None,
            watch_id: 0,
            refresh_again: false,
            lazy: None,
            needs_refresh: false,
            saved_cursor: None,
            saved_row: None,
            saved_top: 0,
            top_after_load: None,
            history: Vec::new(),
            hist_pos: 0,
            feed: None,
            filter_mode: false,
            sizing: false,
            resort_after_sizes: false,
            cmp: None,
            archive: None,
            archive_index: None,
            listing_cancel: ListingCancel::default(),
            terminal: None,
        }
    }

    /// Directory the user is looking at (or about to see, during the very first load).
    fn shown_path(&self) -> Option<&WPath> {
        self.model
            .path()
            .or_else(|| self.pending.as_ref().map(|p| &p.path))
            .or_else(|| self.lazy.as_ref().map(|(p, _)| p))
    }

    /// The folder on disk for starting programs and consoles: the shown folder, or for a
    /// folder inside an archive the folder holding the archive.
    fn disk_folder(&self) -> Option<WPath> {
        let archive = self
            .archive
            .as_ref()
            .or_else(|| self.pending.as_ref().and_then(|p| p.archive.as_ref()))
            .map(|l| &l.archive);
        self.shown_path()
            .filter(|p| !p.is_remote())
            .map(|p| working_folder(p, archive))
    }

    /// Tab caption: last folder name, or the root itself.
    fn title(&self) -> String {
        if let Some(t) = &self.terminal {
            return t.title();
        }
        if let Some(t) = &self.feed {
            return t.clone();
        }
        match self.shown_path() {
            Some(p) if p.net_level() == Some(NetLevel::Network) => "Network".into(),
            Some(p) => match p.parent() {
                Some((_, name)) => String::from_utf16_lossy(&name),
                None => p.to_string().trim_end_matches('\\').to_string(),
            },
            None => "?".into(),
        }
    }

    /// The title as the tab control gets it: every tab has room for a ×.
    fn strip_title(&self) -> String {
        self.title() + tabs::CLOSE_ROOM
    }

    /// Name of the entry under `row`, if it is a real entry (not "..").
    fn name_at(&self, row: Option<usize>) -> Option<Vec<u16>> {
        match self.model.row(row?) {
            Some(Row::Entry(_, e)) => Some(e.name.to_vec()),
            _ => None,
        }
    }
}

struct Panel {
    list: Cell<HWND>,
    tab_strip: Cell<HWND>,
    rects: Cell<PanelRects>,
    tabs: RefCell<Vec<TabState>>,
    active_tab: Cell<usize>,
    /// The tab whose × the mouse is over / was pressed on.
    close_hot: Cell<Option<usize>>,
    close_press: Cell<Option<usize>>,
    /// Label and space of the shown volume (None until read).
    drive_info: RefCell<Option<DriveInfo>>,
    /// A drive info read is running / another one is wanted after it.
    info_busy: Cell<bool>,
    info_again: Cell<bool>,
    /// Last folder shown per drive letter: a drive button goes back there.
    last_dir: RefCell<HashMap<char, WPath>>,
    /// The list as a drop target, revoked when the list is destroyed.
    drop_reg: RefCell<Option<sc_shell::dnd::DropRegistration>>,
    /// The list's own scroll bars, vertical and horizontal (`MainWindow::own_dark`).
    bars: [Cell<HWND>; 2],
}

impl Panel {
    fn new() -> Self {
        Self {
            list: Cell::new(HWND::default()),
            tab_strip: Cell::new(HWND::default()),
            rects: Cell::new(PanelRects::default()),
            tabs: RefCell::new(vec![TabState::new()]),
            active_tab: Cell::new(0),
            close_hot: Cell::new(None),
            close_press: Cell::new(None),
            drive_info: RefCell::new(None),
            info_busy: Cell::new(false),
            info_again: Cell::new(false),
            last_dir: RefCell::new(HashMap::new()),
            drop_reg: RefCell::new(None),
            bars: [Cell::new(HWND::default()), Cell::new(HWND::default())],
        }
    }

    fn list(&self) -> HWND {
        self.list.get()
    }

    /// State of the active tab.
    fn st(&self) -> Ref<'_, TabState> {
        let i = self.active_tab.get();
        Ref::map(self.tabs.borrow(), |t| &t[i])
    }

    fn st_mut(&self) -> RefMut<'_, TabState> {
        let i = self.active_tab.get();
        RefMut::map(self.tabs.borrow_mut(), |t| &mut t[i])
    }

    /// Non-panicking variant for handlers that may run re-entrantly.
    fn try_st(&self) -> Option<Ref<'_, TabState>> {
        let i = self.active_tab.get();
        self.tabs.try_borrow().ok().map(|t| Ref::map(t, |t| &t[i]))
    }

    fn tab_count(&self) -> usize {
        self.tabs.borrow().len()
    }
}

/// Hover target in the drive bar or the info bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopHot {
    Drive(DriveSlot),
    Info(InfoButton),
}

/// Result of a finished file operation, sent from its worker thread.
struct OpDone {
    panel: usize,
    focus: Option<Vec<u16>>,
    unmark: bool,
    /// The folder the panel showed when the operation started: its marks are cleared only
    /// if it still shows it.
    base: Option<WPath>,
    outcome: OpOutcome,
    /// A file to open in the editor once the operation is done (Shift+F4).
    edit: Option<WPath>,
}

struct MainWindow {
    hwnd: Cell<HWND>,
    settings: RefCell<Settings>,
    /// Which key runs which command: the defaults and the changes in `settings`.
    keymap: RefCell<Keymap>,
    settings_location: Option<SettingsLocation>,
    /// What went wrong reading or saving the settings, for the About box.
    settings_error: RefCell<Option<String>>,
    /// Saves the settings off this thread (`save_settings_soon`); started when first
    /// needed, None inside when no thread could be had.
    saver: std::cell::OnceCell<Option<sc_core::settings::Saver>>,
    /// What a save on that thread failed with, until `WM_APP_SETTINGS_FAILED` shows it.
    save_failure: Arc<std::sync::Mutex<Option<String>>>,
    dark: DarkMode,
    theme: RefCell<Theme>,
    dpi_awareness_v2: bool,
    comctl_version: Option<(u32, u32)>,
    panels: [Panel; PANELS],
    active: Cell<usize>,
    icons: RefCell<Option<Icons>>,
    tx: Sender<ListEvent>,
    rx: Receiver<ListEvent>,
    op_tx: Sender<OpDone>,
    op_rx: Receiver<OpDone>,
    restat_tx: Sender<Restat>,
    restat_rx: Receiver<Restat>,
    /// Per panel: the latest check of a search results tab; older results are dropped.
    restat_token: [Cell<u64>; PANELS],
    size_tx: Sender<SizeEvent>,
    size_rx: Receiver<SizeEvent>,
    info_tx: Sender<(usize, Option<DriveInfo>)>,
    info_rx: Receiver<(usize, Option<DriveInfo>)>,
    adb_tx: Sender<console::AdbAnswer>,
    adb_rx: Receiver<console::AdbAnswer>,
    /// An ADB request is under way: a second click waits for it.
    adb_busy: Cell<bool>,
    /// Drives shown in the drive bars; refreshed on navigation and device changes.
    drives: RefCell<Vec<Drive>>,
    drive_icons: IconCache,
    /// Drive bar / info bar item under the mouse.
    hot_top: Cell<Option<(usize, TopHot)>>,
    next_watch_id: Cell<u64>,
    /// Listing generations are unique across all tabs, so a late result from one tab
    /// can never be mistaken for the current load of another.
    next_gen: Cell<u64>,
    /// IContextMenu2/3 of the open context menu, for menu message forwarding.
    menu_handler: RefCell<Option<MenuHandler>>,
    /// The title bar the app paints itself, where Windows has no dark one
    /// (`apply_caption`).
    caption: caption::State,
    /// Left panel share of the width available to both panels.
    split_ratio: Cell<f64>,
    splitter: Cell<RECT>,
    dragging: Cell<bool>,
    client: Cell<(i32, i32)>,
    /// Bottom bar: command line combo box, its row, the prompt area and the button row.
    combo: Cell<HWND>,
    cmd_row: Cell<RECT>,
    prompt_rect: Cell<RECT>,
    /// Last position given to the combo box (avoids redundant moves).
    combo_rect: Cell<RECT>,
    button_row: Cell<RECT>,
    /// Button under the mouse / held down (mouse captured).
    hot_button: Cell<Option<usize>>,
    pressed_button: Cell<Option<usize>>,
    tracking_leave: Cell<bool>,
    /// Ctrl+Alt+letters quick search: typed prefix and the time of the last key.
    quick_search: RefCell<(Vec<u16>, Option<Instant>)>,
    /// High surrogate of a character typed into the command line, waiting for its pair.
    pending_surrogate: Cell<Option<u16>>,
    /// Character of a key the panel handled: its WM_CHAR is dropped when it arrives.
    swallow_char: Cell<Option<u16>>,
    /// The section the configuration window was last closed on: it opens there again.
    config_section: Cell<crate::config_dialog::Section>,
    /// The format, compression and Move of the last Alt+F5, while the app runs.
    pack_last: Cell<(
        sc_core::archive::pack::PackFormat,
        sc_core::archive::pack::Level,
        bool,
    )>,
    /// Last frame of the window while neither minimized nor maximized (screen pixels):
    /// saved at exit so the next start opens at the same place.
    normal_rect: Cell<Option<RECT>>,
    /// Archives entered so far (by extension or Ctrl+PgDn, or restored): paths below them
    /// are archive locations without asking the disk.
    known_archives: RefCell<Vec<WPath>>,
    /// Archives of restored tabs: kept known for the whole session.
    pinned_archives: RefCell<Vec<WPath>>,
    /// Results of extracting files opened from archives (Enter, F3, F4).
    extract_tx: std::sync::mpsc::Sender<Extracted>,
    extract_rx: std::sync::mpsc::Receiver<Extracted>,
    /// Per panel: the extraction Enter/F3/F4 inside an archive is waiting for.
    opening: RefCell<[Option<Opening>; PANELS]>,
    /// Archive passwords, while a tab shows the archive.
    passwords: RefCell<Passwords>,
    /// Right button held on a list (TC-style: short press marks, drag marks a range,
    /// long press opens the context menu).
    right_press: Cell<Option<RightPress>>,
    /// Click on the cursor row of the focused list: (panel, row) waiting for the
    /// double-click time to pass before the in-place rename starts.
    slow_click: Cell<Option<(usize, usize)>>,
    /// The entry the last left click selected: a rename takes a second click on the same one.
    last_click: RefCell<Option<ClickedEntry>>,
    /// The in-place rename box while it is open.
    inline_rename: RefCell<Option<InlineRename>>,
    /// Copy/move jobs not finished yet, by job id.
    copy_jobs: RefCell<HashMap<u64, CopyJob>>,
    job_tx: Sender<(u64, JobEvent)>,
    job_rx: Receiver<(u64, JobEvent)>,
    /// F2 Queue: these jobs run one after another.
    queue: JobQueue,
    /// Exit is waiting for the cancelled jobs to finish.
    exiting: Cell<bool>,
    /// Shell operations (`IFileOperation`: F8, rename, F7, copies handed to Windows) not
    /// finished yet. They run on their own threads, which end with the process.
    shell_ops: Cell<usize>,
    /// Files edited (F4) from archives, to be offered for saving back.
    edit_sessions: RefCell<Vec<Session>>,
    next_edit: Cell<u64>,
    /// "Update and exit": close once the update jobs have finished.
    exit_after_saves: Cell<bool>,
    /// Shift+F2 is on: the folders compared and the run whose results count.
    compare: RefCell<Option<CompareRun>>,
    /// Ctrl+Shift+F2 is comparing for a synchronization (Esc cancels).
    sync_run: RefCell<Option<CompareRun>>,
    next_compare: Cell<u64>,
    cmp_tx: Sender<CmpMsg>,
    cmp_rx: Receiver<CmpMsg>,
    /// Items being dragged out of a panel, while the drag runs.
    drag_source: RefCell<Option<drag::DragItems>>,
    /// The folder row a drag hovers over: (panel, row), highlighted.
    drop_hover: Cell<Option<(usize, usize)>>,
    /// A drop waiting for its WM_APP_DROP.
    pending_drop: RefCell<Option<drag::PendingDrop>>,
    /// Set when a left-button press turned into a drag (no slow-click rename then).
    drag_began: Cell<bool>,
    /// The button bar's window.
    bar: bar::ButtonBar,
    /// Files on SSH servers.
    remote: server::Servers,
    /// GitHub release checks and the update banner.
    updates: updates::UpdateUi,
}

/// The panel status while Ctrl+Shift+F2 compares.
const SYNC_STATUS: &str = "Comparing the folders... (Esc cancels)";

/// A folder present on both sides: its name in the left and in the right panel.
type NamePair = (Box<[u16]>, Box<[u16]>);
/// Names of a folder's entries, as marks are kept.
type NameSet = HashSet<Box<[u16]>>;

/// A folder comparison: the two folders, its token and its cancel flag.
struct CompareRun {
    left: WPath,
    right: WPath,
    token: u64,
    cancel: Arc<std::sync::atomic::AtomicBool>,
}

/// Results of compare workers.
enum CmpMsg {
    /// A folder present on both sides: same contents or not.
    Folder {
        token: u64,
        left: Box<[u16]>,
        right: Box<[u16]>,
        same: bool,
    },
    /// The whole trees for a synchronization (None: cancelled).
    Sync {
        token: u64,
        result: Option<TreeDiff>,
    },
}

/// What F5/F6 or a drop copies or moves.
struct CopyItems {
    /// Panel refreshed after the job, and unmarked if it still shows `base`.
    panel: usize,
    /// Folder the items are in: relative targets are taken from it.
    base: WPath,
    /// Names as shown and counted: relative to `base` for listed items, the leaf names of
    /// dropped files.
    names: Vec<Vec<u16>>,
    sources: Vec<WPath>,
    /// The archive the listed items are in.
    archive: Option<ArchiveLoc>,
    /// Items of `panel`'s listing (false: files dropped from another program).
    listed: bool,
    /// A drop's source keeps its files for us until the job has finished.
    hold: Option<sc_shell::dnd::AsyncDrop>,
}

impl CopyItems {
    fn listed(
        panel: usize,
        base: WPath,
        names: Vec<Vec<u16>>,
        archive: Option<ArchiveLoc>,
    ) -> Self {
        let sources = names.iter().map(|n| base.join(n)).collect();
        Self {
            panel,
            base,
            names,
            sources,
            archive,
            listed: true,
            hold: None,
        }
    }

    /// Files from another program (a drop, the clipboard), by full path. They count as
    /// coming from the deepest folder holding them all, whichever came first; None when
    /// they share none (two drives).
    fn files(panel: usize, sources: Vec<WPath>) -> Option<Self> {
        let base = crate::dnd::drop_base(&sources)?;
        let names = sources
            .iter()
            .filter_map(|p| p.parent().map(|(_, leaf)| leaf))
            .collect();
        Some(Self {
            panel,
            base,
            names,
            sources,
            archive: None,
            listed: false,
            hold: None,
        })
    }
}

/// A copy/move job: its progress window and what is needed once it has finished.
struct CopyJob {
    hwnd: HWND,
    kind: Kind,
    /// Panel and folder the sources came from.
    panel: usize,
    base: WPath,
    /// Target folder, and the new name of a single item ("copy under this name").
    dest: WPath,
    new_name: Option<Vec<u16>>,
    /// Renamed in an archive (Multi-Rename): marks and cursor follow once it is done.
    renamed: Vec<sc_core::multirename::run::Pair>,
    /// The drop this job serves keeps its source's files until the job has finished.
    hold: Option<sc_shell::dnd::AsyncDrop>,
}

#[derive(Clone, Copy)]
struct RightPress {
    panel: usize,
    /// Row pressed on (None: below the last row).
    row: Option<usize>,
    /// Row the mouse was last over.
    last: Option<usize>,
    /// Set once the mouse left the first row: the mark every row passed over gets.
    drag: Option<bool>,
}

/// The entry under a left click.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ClickedEntry {
    panel: usize,
    folder: WPath,
    name: Vec<u16>,
}

struct InlineRename {
    panel: usize,
    edit: HWND,
    base: WPath,
    /// Name as listed (relative "sub\name" in search feeds): only the part after
    /// `leaf_start` is edited.
    name: Vec<u16>,
    leaf_start: usize,
    old: String,
    /// The panel showed an archive when the box opened: the rename is an archive edit. Kept so
    /// that a box ending after a tab switch never renames in another place.
    in_archive: bool,
}

pub fn run() -> Result<()> {
    // OLE, not only COM: drag and drop needs it (an STA all the same).
    let _ole = OleApartment::init()?;
    // Temp folders left by runs that crashed (files opened from archives).
    let _ = std::thread::Builder::new()
        .name("sc-temp-cleanup".into())
        .spawn(archive_temp::cleanup_stale_at_start);
    // The exe an earlier version's self-update left next to this one.
    updates::remove_old_exe_at_start();
    init_common_controls();

    let settings_location = portable::resolve_for_current_process();
    // Panics are written next to the settings (or to the temp folder) for a bug report.
    crash::install(
        settings_location
            .as_ref()
            .and_then(|l| l.file.parent().map(|d| d.join("crash.log")))
            .unwrap_or_else(|| std::env::temp_dir().join("RustCommander-crash.log")),
    );
    let (settings, settings_error) = match &settings_location {
        // A file that cannot be read is set aside, never saved over, and the user is told.
        Some(loc) => {
            let (s, note) = Settings::load_or_set_aside(&loc.file);
            if let Some(note) = &note {
                let text = wide(note);
                // SAFETY: NUL-terminated strings that outlive the call; no window yet.
                unsafe {
                    crate::util::message_box(
                        None,
                        PCWSTR(text.as_ptr()),
                        APP_TITLE,
                        MB_OK | MB_ICONWARNING | MB_SETFOREGROUND,
                    );
                }
            }
            (s, note)
        }
        None => (
            Settings::default(),
            Some("no writable settings location".to_string()),
        ),
    };

    let dark = DarkMode::new(settings.undocumented_dark_mode);
    // SAFETY: no preconditions.
    let system_dpi = unsafe { GetDpiForSystem() };
    let saved_window = settings
        .window
        .map(|p| fit_to_monitor(p, scale(WINDOW_EDGE_SLACK, system_dpi)));
    viewer::set_placement(settings.viewer);
    let is_dark = effective_dark(settings.theme_mode);
    // Must be set before any window exists so menus pick it up.
    dark.set_app_dark(is_dark);

    let (tx, rx) = channel();
    let (extract_tx, extract_rx) = channel();
    let (op_tx, op_rx) = channel();
    let (restat_tx, restat_rx) = channel();
    let (size_tx, size_rx) = channel();
    let (cmp_tx, cmp_rx) = channel();
    let (info_tx, info_rx) = channel();
    let (adb_tx, adb_rx) = channel();
    let (job_tx, job_rx) = channel();
    let theme = Theme::styled(is_dark, system_dpi, &settings.fonts, &settings.colors);
    let keymap = Keymap::new(commands::defaults(), &settings.hotkeys);
    commands::set_editor_keys(&settings.hotkeys);
    let state = Box::new(MainWindow {
        hwnd: Cell::new(HWND::default()),
        keymap: RefCell::new(keymap),
        settings: RefCell::new(settings),
        settings_location,
        settings_error: RefCell::new(settings_error),
        saver: std::cell::OnceCell::new(),
        save_failure: Arc::new(std::sync::Mutex::new(None)),
        dark,
        theme: RefCell::new(theme),
        dpi_awareness_v2: is_per_monitor_v2(),
        comctl_version: comctl_version(),
        panels: [Panel::new(), Panel::new()],
        active: Cell::new(0),
        icons: RefCell::new(None),
        tx,
        rx,
        op_tx,
        op_rx,
        restat_tx,
        restat_rx,
        restat_token: [Cell::new(0), Cell::new(0)],
        size_tx,
        size_rx,
        info_tx,
        info_rx,
        adb_tx,
        adb_rx,
        adb_busy: Cell::new(false),
        drives: RefCell::new(drivebar::list_drives()),
        drive_icons: IconCache::default(),
        hot_top: Cell::new(None),
        next_watch_id: Cell::new(0),
        next_gen: Cell::new(0),
        menu_handler: RefCell::new(None),
        caption: caption::State::default(),
        split_ratio: Cell::new(0.5),
        splitter: Cell::new(RECT::default()),
        dragging: Cell::new(false),
        client: Cell::new((0, 0)),
        combo: Cell::new(HWND::default()),
        cmd_row: Cell::new(RECT::default()),
        prompt_rect: Cell::new(RECT::default()),
        combo_rect: Cell::new(RECT::default()),
        button_row: Cell::new(RECT::default()),
        hot_button: Cell::new(None),
        pressed_button: Cell::new(None),
        tracking_leave: Cell::new(false),
        quick_search: RefCell::new((Vec::new(), None)),
        pending_surrogate: Cell::new(None),
        swallow_char: Cell::new(None),
        config_section: Cell::default(),
        pack_last: Cell::default(),
        normal_rect: Cell::new(None),
        known_archives: RefCell::new(Vec::new()),
        pinned_archives: RefCell::new(Vec::new()),
        extract_tx,
        extract_rx,
        opening: RefCell::new([None, None]),
        passwords: RefCell::new(Passwords::default()),
        right_press: Cell::new(None),
        slow_click: Cell::new(None),
        last_click: RefCell::new(None),
        inline_rename: RefCell::new(None),
        copy_jobs: RefCell::new(HashMap::new()),
        job_tx,
        job_rx,
        queue: JobQueue::new(),
        exiting: Cell::new(false),
        shell_ops: Cell::new(0),
        edit_sessions: RefCell::new(Vec::new()),
        next_edit: Cell::new(1),
        exit_after_saves: Cell::new(false),
        compare: RefCell::new(None),
        sync_run: RefCell::new(None),
        next_compare: Cell::new(1),
        cmp_tx,
        cmp_rx,
        drag_source: RefCell::new(None),
        drop_hover: Cell::new(None),
        pending_drop: RefCell::new(None),
        drag_began: Cell::new(false),
        bar: bar::ButtonBar::new(),
        remote: server::Servers::new(),
        updates: updates::UpdateUi::new(),
    });

    // SAFETY: no preconditions; NULL module name means the exe itself.
    let hinstance = unsafe { GetModuleHandleW(None) }?;
    register_class(hinstance.into())?;

    // Saved position, or let Windows pick one with the default size.
    let (x, y, w, h) = match saved_window {
        Some(p) => (p.left, p.top, p.width(), p.height()),
        None => {
            let (w, h) = window_size_for_client(INITIAL_SIZE, system_dpi);
            (CW_USEDEFAULT, CW_USEDEFAULT, w, h)
        }
    };
    // Owned by the window once created (destroyed with it).
    let main_menu = menu::build()?;
    menu::show_keys(main_menu, &state.keymap.borrow());
    // Ownership goes to the window for its lifetime and comes back after the loop.
    // While the window lives, the state is only accessed through shared references.
    let state_ptr: *const MainWindow = Box::into_raw(state);
    // SAFETY: class is registered; lpParam is our state pointer, read in WM_NCCREATE.
    let created = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS_NAME,
            APP_TITLE,
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            x,
            y,
            w,
            h,
            None,
            Some(main_menu),
            Some(hinstance.into()),
            Some(state_ptr as *const _),
        )
    };
    let hwnd = match created {
        Ok(hwnd) => {
            crash::set_main_window(hwnd);
            hwnd
        }
        Err(e) => {
            // SAFETY: window creation failed, so the window no longer references the state.
            drop(unsafe { Box::from_raw(state_ptr as *mut MainWindow) });
            return Err(e);
        }
    };

    {
        // SAFETY: the state stays alive until after the message loop; only shared
        // references to it exist (see the module docs).
        let app = unsafe { &*state_ptr };
        // SAFETY: valid HWND.
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let (is_dark, old_dpi) = {
            let t = app.theme.borrow();
            (t.is_dark, t.dpi)
        };
        // The window may have been placed on a monitor whose DPI differs from the system DPI.
        // A restored frame keeps its saved pixel size; only the default size is rescaled.
        if dpi != old_dpi {
            app.set_theme(app.make_theme(is_dark, dpi));
        }
        if dpi != old_dpi && saved_window.is_none() {
            let (w, h) = window_size_for_client(INITIAL_SIZE, dpi);
            // SAFETY: valid HWND; re-enters wndproc (WM_SIZE), no borrows are held.
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    w,
                    h,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        // Theme the frame while still hidden: no light flash on first show.
        app.dark.apply_to_window(hwnd, is_dark);
        app.apply_caption(is_dark);
        let first = app.panels[0].list();
        // SAFETY: valid HWNDs.
        unsafe {
            // SW_SHOWDEFAULT follows the shortcut's "Run" setting; a window closed while
            // maximized comes back maximized (and restores to its saved frame).
            let show = match saved_window {
                Some(p) if p.maximized => SW_SHOWMAXIMIZED,
                _ => SW_SHOWDEFAULT,
            };
            let _ = ShowWindow(hwnd, show);
            let _ = UpdateWindow(hwnd);
            let _ = SetFocus(Some(first));
            SetTimer(Some(hwnd), TIMER_PREWARM_MENU, PREWARM_MENU_DELAY_MS, None);
            SetTimer(
                Some(hwnd),
                updates::TIMER_UPDATE_CHECK,
                updates::FIRST_CHECK_MS,
                None,
            );
        }
    }

    let mut msg = MSG::default();
    // SAFETY: standard message loop on the thread that owns the window.
    unsafe {
        // GetMessageW returns -1 on error; treat it like WM_QUIT.
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if search::is_dialog_message(&msg)
                || copy_window::is_dialog_message(&msg)
                || crate::editor::is_dialog_message(&msg)
            {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // SAFETY: the window is destroyed (WM_NCDESTROY cleared GWLP_USERDATA) and no
    // reference to the state remains; we own it again.
    drop(unsafe { Box::from_raw(state_ptr as *mut MainWindow) });
    archive_temp::cleanup_on_exit();
    Ok(())
}

fn init_common_controls() {
    let icc = INITCOMMONCONTROLSEX {
        dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_STANDARD_CLASSES
            | ICC_LISTVIEW_CLASSES
            | ICC_TAB_CLASSES
            | ICC_BAR_CLASSES
            | ICC_PROGRESS_CLASS,
    };
    // SAFETY: icc is a valid, fully initialized struct.
    unsafe {
        let _ = InitCommonControlsEx(&icc);
    }
}

fn register_class(hinstance: HINSTANCE) -> Result<()> {
    let (icon, icon_small) = app_icons(hinstance);
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wndproc),
        hInstance: hinstance,
        hIcon: icon,
        hIconSm: icon_small,
        // SAFETY: loading a predefined system cursor.
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }?,
        // No class brush: we paint everything ourselves, so there is no white erase flash.
        hbrBackground: HBRUSH::default(),
        lpszClassName: CLASS_NAME,
        ..Default::default()
    };
    // SAFETY: wc is fully initialized and its strings are static.
    if unsafe { RegisterClassExW(&wc) } == 0 {
        return Err(windows::core::Error::from_thread());
    }
    Ok(())
}

/// How far (96-DPI units) a restored frame may stick out of the work area. The frame
/// includes invisible resize borders, so a window flush with a screen edge has a slightly
/// negative left; without slack it would creep a few pixels on every start.
pub const WINDOW_EDGE_SLACK: i32 = 16;

/// The saved frame moved (and shrunk if needed) into the work area of the nearest monitor,
/// so a window saved on a monitor that is now gone or smaller stays reachable.
pub fn fit_to_monitor(p: WindowPlacement, slack: i32) -> WindowPlacement {
    let rc = RECT {
        left: p.left,
        top: p.top,
        right: p.right,
        bottom: p.bottom,
    };
    // SAFETY: rc is a valid RECT; DEFAULTTONEAREST always returns a monitor.
    let monitor = unsafe { MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: mi is sized correctly.
    if !unsafe { GetMonitorInfoW(monitor, &mut mi) }.as_bool() {
        return p;
    }
    let w = mi.rcWork;
    p.fit_into((
        w.left - slack,
        w.top - slack,
        w.right + slack,
        w.bottom + slack,
    ))
}

/// Outer window size for a desired client size (in 96-DPI units) at `dpi`.
fn window_size_for_client(client: (i32, i32), dpi: u32) -> (i32, i32) {
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: scale(client.0, dpi),
        bottom: scale(client.1, dpi),
    };
    // SAFETY: rc is a valid RECT; style flags match the ones used in CreateWindowExW.
    let ok = unsafe {
        AdjustWindowRectExForDpi(
            &mut rc,
            WS_OVERLAPPEDWINDOW,
            true, // menu bar
            WINDOW_EX_STYLE::default(),
            dpi,
        )
    };
    if ok.is_err() {
        return (scale(client.0, dpi), scale(client.1, dpi));
    }
    (rc.right - rc.left, rc.bottom - rc.top)
}

fn effective_dark(mode: ThemeMode) -> bool {
    match mode {
        ThemeMode::System => darkmode::system_prefers_dark(),
        ThemeMode::Light => false,
        ThemeMode::Dark => true,
    }
}

fn is_per_monitor_v2() -> bool {
    // SAFETY: no preconditions.
    unsafe {
        AreDpiAwarenessContextsEqual(
            GetThreadDpiAwarenessContext(),
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        )
        .as_bool()
    }
}

/// Version of the comctl32.dll actually loaded: 6.x means the manifest works, 5.x means it does not.
fn comctl_version() -> Option<(u32, u32)> {
    type DllGetVersionFn = unsafe extern "system" fn(*mut DLLVERSIONINFO) -> HRESULT;
    // SAFETY: comctl32 is loaded by InitCommonControlsEx; DllGetVersion has this documented signature.
    unsafe {
        let module = GetModuleHandleW(w!("comctl32.dll")).ok()?;
        let proc = GetProcAddress(module, s!("DllGetVersion"))?;
        let get_version: DllGetVersionFn = std::mem::transmute(proc);
        let mut info = DLLVERSIONINFO {
            cbSize: size_of::<DLLVERSIONINFO>() as u32,
            ..Default::default()
        };
        get_version(&mut info)
            .is_ok()
            .then_some((info.dwMajorVersion, info.dwMinorVersion))
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: the arguments go on as Windows gave them. The guard keeps a panic from
    // unwinding into Windows, which would end the process (see `crash`).
    crate::crash::guard(LRESULT(0), || wndproc_unguarded(hwnd, msg, wparam, lparam))
}

/// The body of `wndproc`, run under its panic guard.
fn wndproc_unguarded(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: GWLP_USERDATA is either 0 or the MainWindow pointer stored in WM_NCCREATE,
    // which stays valid until WM_NCDESTROY clears it. Only shared references are created,
    // so re-entrant calls are sound. All calls happen on the UI thread.
    unsafe {
        if msg == WM_NCCREATE {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            let state = cs.lpCreateParams as *const MainWindow;
            (*state).hwnd.set(hwnd);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const MainWindow;
        if state.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        if msg == WM_NCDESTROY {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        (*state).handle(msg, wparam, lparam)
    }
}

/// Subclass procedure of both list views: TC-style keys and dark header text.
/// `id` is the panel index, `refdata` the MainWindow pointer.
unsafe extern "system" fn list_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    refdata: usize,
) -> LRESULT {
    // SAFETY: the arguments go on as Windows gave them. The guard keeps a panic from
    // unwinding into Windows, which would end the process (see `crash`).
    crate::crash::guard(LRESULT(0), || unsafe {
        list_subclass_unguarded(hwnd, msg, wparam, lparam, id, refdata)
    })
}

/// The body of `list_subclass`, run under its panic guard.
unsafe fn list_subclass_unguarded(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    refdata: usize,
) -> LRESULT {
    // SAFETY: the subclass is installed in WM_CREATE with the MainWindow pointer, which
    // outlives every child window (children are destroyed before the state is dropped).
    // Only a shared reference is created. All calls happen on the UI thread.
    unsafe {
        let app = &*(refdata as *const MainWindow);
        match msg {
            // TC-style right button: the list's own handling (a modal drag loop, then
            // NM_RCLICK) is skipped entirely.
            WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => {
                app.on_right_down(id, point_from_lparam(lparam));
                return LRESULT(0);
            }
            WM_RBUTTONUP => {
                app.on_right_up(id);
                return LRESULT(0);
            }
            WM_MOUSEMOVE if app.right_press.get().is_some_and(|p| p.panel == id) => {
                app.on_right_drag(id, point_from_lparam(lparam));
                return LRESULT(0);
            }
            WM_CAPTURECHANGED => app.cancel_right_press(id),
            WM_TIMER if wparam.0 == TIMER_LONG_PRESS => {
                app.on_long_press(id);
                return LRESULT(0);
            }
            WM_TIMER if wparam.0 == TIMER_SLOW_CLICK => {
                app.on_slow_click(id);
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                app.disarm_slow_click();
                let candidate = app.slow_click_candidate(id, point_from_lparam(lparam));
                app.drag_began.set(false);
                // Returns once the button is released or a drag (LVN_BEGINDRAG) has ended.
                let r = DefSubclassProc(hwnd, msg, wparam, lparam);
                if let Some(row) = candidate
                    && !app.drag_began.get()
                {
                    app.arm_slow_click(id, row);
                }
                return r;
            }
            WM_LBUTTONDBLCLK => app.forget_click(id),
            // Own scroll bars (`listscroll`). The native ones are not painted: a list
            // without a border has nothing else outside its client area.
            WM_NCPAINT if app.own_dark() => return LRESULT(0),
            // The own ones follow the native ones, which come, go and move with the
            // list's size and rows, and show where the list stands once it has painted.
            WM_WINDOWPOSCHANGED | WM_PAINT if app.own_dark() => {
                let r = DefSubclassProc(hwnd, msg, wparam, lparam);
                app.sync_list_bars(id);
                return r;
            }
            // Another control, window or program: a click that comes back selects first.
            WM_KILLFOCUS => app.forget_click(id),
            // The box does not follow the rows: finish the rename before they move.
            // The rows move under the box: it closes without renaming (Enter or leaving
            // the box renames).
            WM_MOUSEWHEEL | WM_VSCROLL | WM_HSCROLL => app.end_inline_rename(false, None),
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                app.forget_click(id);
                // F10 arrives as WM_SYSKEYDOWN without Alt, so check the Alt state: the
                // keyboard, or the message's own context bit (bit 29, KF_ALTDOWN).
                let alt = key_down(VK_MENU) || (msg == WM_SYSKEYDOWN && (lparam.0 >> 29) & 1 == 1);
                app.swallow_char.set(None);
                let vk = VIRTUAL_KEY(wparam.0 as u16);
                if app.on_list_key(id, vk, alt) {
                    // A handled key must not also type its character (Num+ gives '+',
                    // which would land in the command line).
                    app.swallow_char.set(key_char(vk, lparam));
                    return LRESULT(0);
                }
            }
            // Space and control characters must not reach the list's type-ahead search.
            WM_CHAR | WM_SYSCHAR
                if app.swallow_char.get().is_some()
                    && app.swallow_char.get() == Some(wparam.0 as u16) =>
            {
                app.swallow_char.set(None);
                return LRESULT(0);
            }
            WM_CHAR if app.filter_char(id, wparam.0 as u16) => return LRESULT(0),
            WM_CHAR if wparam.0 <= 0x20 => return LRESULT(0),
            // Printable characters go to the command line (TC behavior).
            WM_CHAR if wparam.0 != 0x7F => {
                app.cmd_type_char(wparam.0 as u16);
                return LRESULT(0);
            }
            WM_NOTIFY => {
                let hdr = &*(lparam.0 as *const NMHDR);
                if hdr.code == NM_CUSTOMDRAW
                    && hdr.hwndFrom == listview::header(hwnd)
                    && let Some(r) = app.header_custom_draw(lparam)
                {
                    return r;
                }
                // The hidden Ext column stays hidden: no dragging or double-clicking its
                // divider open.
                if matches!(
                    hdr.code,
                    HDN_BEGINTRACKW | HDN_BEGINTRACKA | HDN_DIVIDERDBLCLICKW | HDN_DIVIDERDBLCLICKA
                ) && hdr.hwndFrom == listview::header(hwnd)
                    && (*(lparam.0 as *const NMHEADERW)).iItem == COL_EXT as i32
                    && app.ext_after_name()
                {
                    return LRESULT(1);
                }
            }
            // Before the window goes: the drop target points at the window state.
            WM_DESTROY => app.revoke_drop_target(id),
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(hwnd, Some(list_subclass), id);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// Subclass procedure of the command line's edit box: Enter runs, Esc/Tab go back to
/// the panel, F-keys act on the active panel.
unsafe extern "system" fn cmd_edit_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    refdata: usize,
) -> LRESULT {
    // SAFETY: the arguments go on as Windows gave them. The guard keeps a panic from
    // unwinding into Windows, which would end the process (see `crash`).
    crate::crash::guard(LRESULT(0), || unsafe {
        cmd_edit_subclass_unguarded(hwnd, msg, wparam, lparam, id, refdata)
    })
}

/// The body of `cmd_edit_subclass`, run under its panic guard.
unsafe fn cmd_edit_subclass_unguarded(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    refdata: usize,
) -> LRESULT {
    // SAFETY: same contract as list_subclass: shared reference to the live MainWindow,
    // UI thread only.
    unsafe {
        let app = &*(refdata as *const MainWindow);
        match msg {
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let alt = key_down(VK_MENU) || (msg == WM_SYSKEYDOWN && (lparam.0 >> 29) & 1 == 1);
                if app.on_cmd_key(VIRTUAL_KEY(wparam.0 as u16), alt) {
                    return LRESULT(0);
                }
            }
            // Enter, Esc and Tab are handled on key down; their characters would only beep.
            WM_CHAR if matches!(wparam.0, 0x0D | 0x1B | 0x09) => return LRESULT(0),
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(hwnd, Some(cmd_edit_subclass), id);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// Subclass procedure of the tab strips: custom painting and middle-click close.
unsafe extern "system" fn tab_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    refdata: usize,
) -> LRESULT {
    // SAFETY: the arguments go on as Windows gave them. The guard keeps a panic from
    // unwinding into Windows, which would end the process (see `crash`).
    crate::crash::guard(LRESULT(0), || unsafe {
        tab_subclass_unguarded(hwnd, msg, wparam, lparam, id, refdata)
    })
}

/// The body of `tab_subclass`, run under its panic guard.
unsafe fn tab_subclass_unguarded(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    refdata: usize,
) -> LRESULT {
    // SAFETY: same contract as list_subclass: shared reference to the live MainWindow,
    // UI thread only.
    unsafe {
        let app = &*(refdata as *const MainWindow);
        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                app.paint_tab_strip(id, hwnd);
                return LRESULT(0);
            }
            // The × of a console's tab: a press and a release on it close the tab.
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let hit = app.tab_close_at(id, point_from_lparam(lparam));
                app.panels[id].close_press.set(hit);
                if hit.is_some() {
                    return LRESULT(0);
                }
            }
            WM_LBUTTONUP => {
                if let Some(tab) = app.panels[id].close_press.take() {
                    if app.tab_close_at(id, point_from_lparam(lparam)) == Some(tab) {
                        app.close_tab(id, tab);
                    }
                    return LRESULT(0);
                }
            }
            WM_MOUSEMOVE => app.hover_tab_close(id, point_from_lparam(lparam)),
            WM_MOUSELEAVE => app.set_tab_close_hot(id, None),
            WM_MBUTTONUP => {
                if let Some(tab) = tabs::hit_test(hwnd, point_from_lparam(lparam)) {
                    app.close_tab(id, tab);
                }
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(hwnd, Some(tab_subclass), id);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// The colors of the lists' own scroll bars in `theme`.
fn scroll_colors(theme: &Theme) -> listscroll::Colors {
    let p = &theme.palette;
    listscroll::Colors {
        track: p.scroll_track,
        thumb: p.scroll_thumb,
        thumb_hot: p.scroll_thumb_hot,
        thumb_pressed: p.scroll_thumb_pressed,
    }
}

fn send_font(hwnd: HWND, font: windows::Win32::Graphics::Gdi::HFONT) {
    // SAFETY: valid HWND; the font outlives the control's use of it (the theme keeps it
    // until the next theme is applied to every control).
    unsafe {
        SendMessageW(
            hwnd,
            WM_SETFONT,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(1)),
        );
    }
}

fn invalidate(hwnd: HWND) {
    // SAFETY: valid HWND.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// The character a key press gives with the current keyboard state (without changing
/// dead-key state), if exactly one.
fn key_char(vk: VIRTUAL_KEY, lparam: LPARAM) -> Option<u16> {
    let mut state = [0u8; 256];
    let mut buf = [0u16; 4];
    let scan = ((lparam.0 >> 16) & 0xFF) as u32;
    // SAFETY: valid buffers; flag 4 leaves the keyboard state untouched.
    let n = unsafe {
        GetKeyboardState(&mut state).ok()?;
        ToUnicode(u32::from(vk.0), scan, Some(&state), &mut buf, 4)
    };
    (n == 1).then_some(buf[0])
}

fn key_down(vk: VIRTUAL_KEY) -> bool {
    // SAFETY: no preconditions.
    unsafe { GetKeyState(vk.0 as i32) < 0 }
}

impl MainWindow {
    fn hwnd(&self) -> HWND {
        self.hwnd.get()
    }

    fn next_generation(&self) -> u64 {
        let g = self.next_gen.get() + 1;
        self.next_gen.set(g);
        g
    }

    /// A theme with the fonts and colors the user chose.
    fn make_theme(&self, is_dark: bool, dpi: u32) -> Theme {
        let s = self.settings.borrow();
        Theme::styled(is_dark, dpi, &s.fonts, &s.colors)
    }

    /// The DPI the fixed columns of the lists are sized by (see `Theme::column_dpi`).
    fn column_dpi(&self) -> u32 {
        self.theme.borrow().column_dpi
    }

    fn dpi(&self) -> u32 {
        self.theme.borrow().dpi
    }

    /// Whether the panels show extensions directly after the name, with no Ext column.
    fn ext_after_name(&self) -> bool {
        self.settings.try_borrow().is_ok_and(|s| s.ext_after_name)
    }

    fn handle(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let hwnd = self.hwnd();
        // The own title bar first: painting the frame, and the mouse on its buttons.
        if self.caption.is_on()
            && let Ok(theme) = self.theme.try_borrow()
            && let Some(r) = caption::handle(&self.caption, hwnd, msg, wparam, lparam, &theme)
        {
            return r;
        }
        if matches!(
            msg,
            WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR
        ) {
            // Clone the handler out so no borrow is held while the shell runs code.
            let handler = self.menu_handler.borrow().clone();
            if let Some(r) = handler.and_then(|h| h.handle(msg, wparam, lparam)) {
                return r;
            }
        }
        match msg {
            menu::WM_UAHDRAWMENU | menu::WM_UAHDRAWMENUITEM => {
                if self.dark_menu_bar()
                    && let Ok(theme) = self.theme.try_borrow()
                    && let Some(r) = menu::handle_uah(hwnd, msg, lparam, &theme)
                {
                    return LRESULT(r);
                }
                // SAFETY: plain forwarding.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_NCPAINT | WM_NCACTIVATE => {
                // SAFETY: plain forwarding.
                let r = unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
                if self.dark_menu_bar()
                    && let Ok(theme) = self.theme.try_borrow()
                {
                    menu::paint_bar_line(hwnd, &theme);
                }
                r
            }
            WM_INITMENUPOPUP => {
                self.update_menu_checks();
                // SAFETY: plain forwarding.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_COMMAND if lparam.0 == 0 && hiword(wparam.0) == 0 => {
                if let Some(cmd) = Cmd::from_id(loword(wparam.0) as u16) {
                    self.on_menu(cmd);
                }
                LRESULT(0)
            }
            WM_CREATE => {
                if let Err(e) = self.create_panels() {
                    crate::util::fatal_error(&format!("Cannot create the file panels:\n{e}"));
                    return LRESULT(-1);
                }
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1), // WM_PAINT and the child lists cover everything
            WM_PAINT => {
                self.paint();
                LRESULT(0)
            }
            WM_MOVE => {
                self.remember_normal_rect();
                // SAFETY: plain forwarding.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_SIZE => {
                self.remember_normal_rect();
                self.client.set((
                    loword(lparam.0 as usize) as i32,
                    hiword(lparam.0 as usize) as i32,
                ));
                self.layout();
                LRESULT(0)
            }
            WM_GETMINMAXINFO => {
                let (w, h) = window_size_for_client(MIN_SIZE, self.dpi());
                // SAFETY: lparam points to a MINMAXINFO for this message.
                unsafe {
                    let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
                    mmi.ptMinTrackSize.x = w;
                    mmi.ptMinTrackSize.y = h;
                }
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let dpi = loword(wparam.0);
                let is_dark = self.theme.borrow().is_dark;
                self.set_theme(self.make_theme(is_dark, dpi));
                // SAFETY: lparam points to the suggested window RECT for this message.
                let rc = unsafe { *(lparam.0 as *const RECT) };
                // SAFETY: valid HWND. Re-entrant WM_SIZE recomputes the layout.
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        rc.left,
                        rc.top,
                        rc.right - rc.left,
                        rc.bottom - rc.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                LRESULT(0)
            }
            WM_SETTINGCHANGE => {
                let area = setting_name(lparam);
                let colors_changed = area.as_deref() == Some("ImmersiveColorSet");
                let metrics_changed = wparam.0 as u32 == SPI_SETNONCLIENTMETRICS.0;
                if colors_changed || metrics_changed {
                    self.refresh_theme(metrics_changed);
                }
                // SAFETY: plain forwarding.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_APP_THEMECHANGED => {
                // SAFETY: valid HWND. Repaints menu bar, frame, client area and children.
                unsafe {
                    let _ = DrawMenuBar(hwnd);
                    let _ = RedrawWindow(
                        Some(hwnd),
                        None,
                        None,
                        RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN,
                    );
                }
                LRESULT(0)
            }
            WM_APP_RETHEME => {
                // SAFETY: valid HWND.
                let dpi = unsafe { GetDpiForWindow(hwnd) };
                let is_dark = effective_dark(self.settings.borrow().theme_mode);
                self.dark.set_app_dark(is_dark);
                self.set_theme(self.make_theme(is_dark, dpi));
                self.dark.apply_to_window(hwnd, is_dark);
                self.apply_caption(is_dark);
                // SAFETY: valid HWND.
                unsafe {
                    let _ = SendMessageW(hwnd, WM_APP_THEMECHANGED, None, None);
                }
                LRESULT(0)
            }
            WM_APP_FEED_RESTAT => {
                let done: Vec<Restat> = self.restat_rx.try_iter().collect();
                for r in done {
                    self.on_feed_restat(r);
                }
                LRESULT(0)
            }
            WM_APP_FILEOP_DONE => {
                let done: Vec<OpDone> = self.op_rx.try_iter().collect();
                for d in done {
                    self.on_op_done(d);
                }
                LRESULT(0)
            }
            WM_APP_COPY_EVENT => {
                let events: Vec<(u64, JobEvent)> = self.job_rx.try_iter().collect();
                for (id, ev) in events {
                    self.on_copy_event(id, ev);
                }
                LRESULT(0)
            }
            WM_APP_DIRCHANGED => {
                self.on_dir_changed(wparam.0, lparam.0 as u64);
                LRESULT(0)
            }
            WM_APP_SETTINGS_FAILED => {
                let failure = self
                    .save_failure
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                if let Some(text) = failure {
                    self.show_save_failure(text);
                }
                LRESULT(0)
            }
            WM_APP_FOLDER_ICONS => {
                // A special folder's own icon is known now: the rows are asked again.
                let changed = self
                    .icons
                    .try_borrow_mut()
                    .is_ok_and(|mut icons| icons.as_mut().is_some_and(Icons::take_answers));
                if changed {
                    for panel in &self.panels {
                        listview::invalidate(panel.list());
                    }
                }
                LRESULT(0)
            }
            WM_APP_ADB => {
                let answers: Vec<console::AdbAnswer> = self.adb_rx.try_iter().collect();
                for a in answers {
                    self.on_adb_answer(a);
                }
                LRESULT(0)
            }
            WM_APP_DRIVEINFO => {
                let results: Vec<(usize, Option<DriveInfo>)> = self.info_rx.try_iter().collect();
                for (idx, info) in results {
                    if idx < PANELS {
                        self.on_drive_info(idx, info);
                    }
                }
                LRESULT(0)
            }
            WM_DEVICECHANGE => {
                if matches!(wparam.0, DBT_DEVICEARRIVAL | DBT_DEVICEREMOVECOMPLETE) {
                    self.on_drives_changed();
                }
                LRESULT(1)
            }
            WM_APP_DIRSIZE => {
                let events: Vec<SizeEvent> = self.size_rx.try_iter().collect();
                for ev in events {
                    self.on_size_event(ev);
                }
                LRESULT(0)
            }
            // The search dialog leaves what it hands over in `search`; a message from
            // anyone else finds nothing there.
            WM_APP_SEARCH_GOTO => {
                if let Some(path) = search::take_goto() {
                    self.goto_file(path);
                }
                LRESULT(0)
            }
            WM_APP_SEARCH_FEED => {
                if let Some(feed) = search::take_feed() {
                    self.show_feed(feed);
                }
                LRESULT(0)
            }
            WM_APP_LISTING => {
                let events: Vec<ListEvent> = self.rx.try_iter().collect();
                for ev in events {
                    self.on_list_event(ev);
                }
                LRESULT(0)
            }
            WM_NOTIFY => self.on_notify(wparam, lparam),
            WM_ACTIVATEAPP => {
                // Another program is in front, or this one is again: the folders shown on
                // disks that are polled are looked at less often meanwhile.
                let pace = if wparam.0 != 0 {
                    Pace::Live
                } else {
                    Pace::Background
                };
                for panel in &self.panels {
                    if let Some(st) = panel.try_st()
                        && let Some(w) = &st.watcher
                    {
                        w.set_pace(pace);
                    }
                }
                // SAFETY: the message goes on as it came.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_SETFOCUS => {
                let list = self.focus_hwnd(self.active.get());
                // SAFETY: valid child HWND.
                unsafe {
                    let _ = SetFocus(Some(list));
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                self.on_mouse_down(point_from_lparam(lparam));
                LRESULT(0)
            }
            WM_RBUTTONUP if self.on_right_click_top(point_from_lparam(lparam)) => LRESULT(0),
            WM_MOUSEMOVE => {
                let pt = point_from_lparam(lparam);
                if self.dragging.get() {
                    self.drag_splitter(pt.x);
                } else {
                    self.on_mouse_hover(pt);
                }
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == updates::TIMER_UPDATE_CHECK => {
                self.on_update_timer();
                LRESULT(0)
            }
            crate::update::worker::WM_APP_UPDATE => {
                self.on_update_event();
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                self.tracking_leave.set(false);
                self.banner_leave();
                if self.hot_button.replace(None).is_some() {
                    self.invalidate_buttons();
                }
                if let Some((idx, _)) = self.hot_top.replace(None) {
                    self.invalidate_top(idx);
                }
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_PREWARM_MENU => {
                // SAFETY: valid HWND; one-shot.
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_PREWARM_MENU);
                }
                self.prewarm_context_menu();
                LRESULT(0)
            }
            WM_APP_EXTRACTED => {
                self.on_extracted();
                LRESULT(0)
            }
            drag::WM_APP_DROP => {
                self.on_drop();
                LRESULT(0)
            }
            server::WM_APP_SERVER => {
                self.on_server();
                LRESULT(0)
            }
            terminal::WM_APP_TERMINAL => {
                if let Some(note) = terminal::Note::from_wparam(wparam.0) {
                    self.on_terminal(note, HWND(lparam.0 as _));
                }
                LRESULT(0)
            }
            WM_APP_COMPARE => {
                let msgs: Vec<CmpMsg> = self.cmp_rx.try_iter().collect();
                for m in msgs {
                    self.on_compare_msg(m);
                }
                LRESULT(0)
            }
            WM_APP_EDIT_DONE => {
                self.on_edit_exit(wparam.0 as u64, Exit::from_code(lparam.0));
                LRESULT(0)
            }
            WM_APP_INLINE_END => {
                self.end_inline_rename(wparam.0 == 1, Some(HWND(lparam.0 as _)));
                LRESULT(0)
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                // Our edit children: the command line (edit box and dropdown list) and the
                // in-place rename box.
                let Ok(theme) = self.theme.try_borrow() else {
                    // SAFETY: plain forwarding.
                    return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
                };
                let hdc = HDC(wparam.0 as _);
                // SAFETY: hdc is the control's DC for this message; the brush belongs to
                // the theme, which outlives the control's use of it.
                unsafe {
                    SetTextColor(hdc, theme.palette.list_text);
                    SetBkColor(hdc, theme.palette.list_bg);
                }
                LRESULT(theme.brushes.list_bg.0 as isize)
            }
            WM_LBUTTONUP => {
                self.on_mouse_up(point_from_lparam(lparam));
                if self.dragging.get() {
                    // SAFETY: we own the capture. WM_CAPTURECHANGED resets the flag.
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                self.dragging.set(false);
                if self.pressed_button.replace(None).is_some() {
                    self.invalidate_buttons();
                }
                LRESULT(0)
            }
            WM_SETCURSOR => {
                if loword(lparam.0 as usize) == HTCLIENT && self.cursor_over_splitter() {
                    // SAFETY: loading and setting a predefined system cursor.
                    unsafe {
                        if let Ok(c) = LoadCursorW(None, IDC_SIZEWE) {
                            SetCursor(Some(c));
                        }
                    }
                    return LRESULT(1);
                }
                // SAFETY: plain forwarding.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            crash::WM_APP_PANICKED if crash::panicked() => {
                self.after_panic();
                LRESULT(0)
            }
            WM_QUERYENDSESSION => {
                // Log off, shutdown or an update restart: ask Windows to wait while copies,
                // shell operations or archive edits are not done. The user sees why and may
                // still go on; WM_ENDSESSION then stops what it can.
                let edits = edit_session::pending(&self.edit_sessions.borrow());
                let jobs = self.copy_jobs.borrow().len();
                match busy_reason(jobs, self.shell_ops.get(), edits) {
                    Some(reason) => {
                        let reason = wide(&reason);
                        // SAFETY: our top-level window; NUL-terminated text.
                        unsafe {
                            let _ = ShutdownBlockReasonCreate(hwnd, PCWSTR(reason.as_ptr()));
                        }
                        LRESULT(0)
                    }
                    None => LRESULT(1),
                }
            }
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    // The session ends after this returns: stop the copies so they remove
                    // their unfinished files, and keep the settings.
                    self.exiting.set(true);
                    self.cancel_jobs_and_wait(Some(std::time::Duration::from_secs(4)));
                    let _ = self.save_settings(); // nobody is left to show a failure to
                }
                // SAFETY: our top-level window.
                unsafe {
                    let _ = ShutdownBlockReasonDestroy(hwnd);
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                if !self.ask_unsaved_edits()
                    || !self.ask_consoles()
                    || !self.stop_copy_jobs()
                    || !self.ask_shell_ops()
                {
                    return LRESULT(0);
                }
                if let Err(e) = self.save_settings() {
                    let text = wide(&format!("The settings could not be saved:\n{e}"));
                    // SAFETY: valid owner and NUL-terminated strings.
                    unsafe {
                        crate::util::message_box(
                            Some(hwnd),
                            PCWSTR(text.as_ptr()),
                            APP_TITLE,
                            MB_OK | MB_ICONWARNING,
                        );
                    }
                }
                // SAFETY: plain forwarding (destroys the window).
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_DESTROY => {
                // SAFETY: no preconditions.
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            // SAFETY: plain forwarding.
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    // ----- creation, theme, layout -------------------------------------------------

    fn create_panels(&self) -> Result<()> {
        // SAFETY: no preconditions.
        let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None) }?.into();
        let icons = Icons::new();
        let image_list = icons.image_list;
        *self.icons.borrow_mut() = Some(icons);
        for (i, panel) in self.panels.iter().enumerate() {
            let list = {
                let theme = self.theme.borrow();
                let list = listview::create(self.hwnd(), LIST_ID_BASE + i, hinstance, &theme)?;
                listview::apply_theme(list, &theme, &self.dark);
                list
            };
            listview::set_image_list(list, image_list);
            listview::ask_for_cut_state(list);
            let sort = panel.st().model.sort();
            listview::set_sort_arrow(list, sort.key.column(), sort.descending);
            // SAFETY: list is our child; the MainWindow pointer outlives it (see list_subclass).
            unsafe {
                let _ =
                    SetWindowSubclass(list, Some(list_subclass), i, self as *const Self as usize);
            }
            panel.list.set(list);
            self.register_drop_target(i);
            // Without them the list keeps the bars of Windows.
            for (bar, vertical) in panel.bars.iter().zip([true, false]) {
                if let Ok(h) = listscroll::create(self.hwnd(), hinstance, list, vertical) {
                    listscroll::set_colors(h, scroll_colors(&self.theme.borrow()));
                    bar.set(h);
                }
            }

            let strip = tabs::create(self.hwnd(), TAB_ID_BASE + i, hinstance)?;
            send_font(strip, self.theme.borrow().font);
            // SAFETY: strip is our child; the MainWindow pointer outlives it.
            unsafe {
                let _ =
                    SetWindowSubclass(strip, Some(tab_subclass), i, self as *const Self as usize);
            }
            panel.tab_strip.set(strip);
        }
        let combo = cmdbar::create_combo(self.hwnd(), CMD_COMBO_ID, hinstance)?;
        cmdbar::apply_theme(combo, &self.theme.borrow(), &self.dark);
        let history = self.settings.borrow().cmd_history.clone();
        cmdbar::set_items(combo, &history);
        if let Some(edit) = cmdbar::edit_of(combo) {
            // SAFETY: edit is a child of our combo; the MainWindow pointer outlives it.
            unsafe {
                let _ = SetWindowSubclass(
                    edit,
                    Some(cmd_edit_subclass),
                    0,
                    self as *const Self as usize,
                );
            }
        }
        self.combo.set(combo);
        // Without the bar the app works as before it.
        let _ = self.create_bar(hinstance);
        self.restore_tabs();
        Ok(())
    }

    /// Installs a new theme. The lists switch to the new font before the old one is deleted.
    fn set_theme(&self, theme: Theme) {
        let Ok(mut slot) = self.theme.try_borrow_mut() else {
            // Only possible if a theme change is dispatched while a handler is using the
            // theme. Retry from the message loop instead of panicking.
            // SAFETY: valid HWND.
            unsafe {
                let _ = PostMessageW(Some(self.hwnd()), WM_APP_RETHEME, WPARAM(0), LPARAM(0));
            }
            return;
        };
        let old = std::mem::replace(&mut *slot, theme);
        drop(slot);
        if old.dpi != self.dpi() {
            self.load_bar_icons();
        }
        self.theme_bar();
        {
            // Shared borrow only: re-entrant painting may read the theme meanwhile.
            let theme = self.theme.borrow();
            for p in &self.panels {
                let strip = p.tab_strip.get();
                if !strip.is_invalid() {
                    send_font(strip, theme.font);
                    invalidate(strip);
                }
                let list = p.list();
                if !list.is_invalid() {
                    listview::apply_theme(list, &theme, &self.dark);
                }
                for bar in &p.bars {
                    listscroll::set_colors(bar.get(), scroll_colors(&theme));
                }
            }
            search::apply_theme(&theme, &self.dark);
            copy_window::apply_theme(&theme, &self.dark);
            let combo = self.combo.get();
            if !combo.is_invalid() {
                cmdbar::apply_theme(combo, &theme, &self.dark);
            }
        }
        self.theme_consoles();
        drop(old);
        self.layout();
    }

    /// Re-evaluates the effective theme. `force` rebuilds even if dark/light did not flip
    /// (for example after a system font change).
    fn refresh_theme(&self, force: bool) {
        let mode = self.settings.borrow().theme_mode;
        let is_dark = effective_dark(mode);
        let (was_dark, dpi) = {
            let t = self.theme.borrow();
            (t.is_dark, t.dpi)
        };
        if is_dark == was_dark && !force {
            return;
        }
        let hwnd = self.hwnd();
        self.dark.set_app_dark(is_dark);
        self.set_theme(self.make_theme(is_dark, dpi));
        self.dark.apply_to_window(hwnd, is_dark);
        self.apply_caption(is_dark);
        // SAFETY: valid HWND.
        unsafe {
            let _ = SendMessageW(hwnd, WM_APP_THEMECHANGED, None, None);
        }
    }

    fn layout(&self) {
        // The rename box is not moved with the rows: close it first, without renaming.
        self.end_inline_rename(false, None);
        let (width, height) = self.client.get();
        if width <= 0 || height <= 0 {
            return;
        }
        self.layout_bar(width);
        let top = self.bar_height();
        let dpi = self.dpi();
        let split_w = scale(SPLITTER_WIDTH, dpi);
        let avail = (width - split_w).max(0);
        let min_w = scale(MIN_PANEL_WIDTH, dpi).min(avail / 2);
        let left_w =
            ((avail as f64 * self.split_ratio.get()).round() as i32).clamp(min_w, avail - min_w);
        let tab_h = scale(TAB_STRIP_HEIGHT, dpi);
        let bar_h = scale(PATHBAR_HEIGHT, dpi);
        let foot_h = scale(FOOTER_HEIGHT, dpi);
        let drive_h = scale(drivebar::DRIVEBAR_HEIGHT, dpi);
        let info_h = scale(drivebar::INFOBAR_HEIGHT, dpi);
        // Bottom bar below both panels: command line, then the button row.
        let cmd_h = scale(cmdbar::CMD_ROW_HEIGHT, dpi);
        let buttons_h = scale(cmdbar::BUTTON_ROW_HEIGHT, dpi);
        // The update banner, when there is one, sits between the panels and the command line.
        let banner_h = self.banner_height();
        let min_panels = top + drive_h + info_h + tab_h + bar_h + foot_h;
        let panels_bottom = (height - cmd_h - buttons_h - banner_h).max(min_panels.min(height));
        let height_all = height;
        let height = panels_bottom;
        let cmd_top = (height + banner_h).min(height_all);
        self.set_banner_row(RECT {
            left: 0,
            top: height,
            right: width,
            bottom: cmd_top,
        });
        self.cmd_row.set(RECT {
            left: 0,
            top: cmd_top,
            right: width,
            bottom: (cmd_top + cmd_h).min(height_all),
        });
        self.button_row.set(RECT {
            left: 0,
            top: (cmd_top + cmd_h).min(height_all),
            right: width,
            bottom: height_all,
        });
        self.splitter.set(RECT {
            left: left_w,
            top,
            right: left_w + split_w,
            bottom: height,
        });
        let spans = [(0, left_w), (left_w + split_w, width)];
        for (p, (x0, x1)) in self.panels.iter().zip(spans) {
            let tab_top = top + drive_h + info_h;
            let bar_bottom = tab_top + tab_h + bar_h;
            let list_bottom = (height - foot_h).max(bar_bottom);
            let rects = PanelRects {
                drivebar: RECT {
                    left: x0,
                    top,
                    right: x1,
                    bottom: top + drive_h,
                },
                infobar: RECT {
                    left: x0,
                    top: top + drive_h,
                    right: x1,
                    bottom: tab_top,
                },
                tab_strip: RECT {
                    left: x0,
                    top: tab_top,
                    right: x1,
                    bottom: tab_top + tab_h,
                },
                pathbar: RECT {
                    left: x0,
                    top: tab_top + tab_h,
                    right: x1,
                    bottom: bar_bottom,
                },
                list: RECT {
                    left: x0,
                    top: bar_bottom,
                    right: x1,
                    bottom: list_bottom,
                },
                footer: RECT {
                    left: x0,
                    top: list_bottom,
                    right: x1,
                    bottom: height,
                },
            };
            p.rects.set(rects);
            let strip = p.tab_strip.get();
            if !strip.is_invalid() {
                let r = rects.tab_strip;
                // SAFETY: valid child HWND.
                unsafe {
                    let _ = MoveWindow(
                        strip,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        true,
                    );
                }
            }
        }
        for idx in 0..PANELS {
            self.place_list(idx);
        }
        for idx in 0..PANELS {
            self.show_tab_window(idx);
        }
        self.layout_cmd_line();
        // SAFETY: valid HWND.
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd()), None, false);
        }
    }

    /// The main window gets a title bar painted by the app for the dark theme where
    /// Windows cannot make its own dark (before Windows 10 1809), and its usual one
    /// otherwise. To call once the theme is in place: the frame is painted in its colors.
    fn apply_caption(&self, is_dark: bool) {
        let own = is_dark && !self.dark.dark_title_bar();
        caption::apply(&self.caption, self.hwnd(), own);
    }

    /// Whether the app paints the lists' column headers and scroll bars itself: with the
    /// dark theme where Windows has no dark ones (before Windows 10 1903, or with the
    /// undocumented dark mode turned off).
    fn own_dark(&self) -> bool {
        !self.dark.undoc_active() && self.theme.try_borrow().is_ok_and(|t| t.is_dark)
    }

    /// Whether the app paints the lines between the columns of the lists itself: with the
    /// dark theme wherever Windows does not paint them dark (before Windows 11, or with the
    /// undocumented dark mode turned off).
    fn own_lines(&self) -> bool {
        !self.dark.dark_list_rows() && self.theme.try_borrow().is_ok_and(|t| t.is_dark)
    }

    /// Whether the app paints the cursor row itself: there, and wherever the user has
    /// chosen its colors or those of the list, which Windows would not use for it.
    fn own_rows(&self) -> bool {
        self.own_lines() || self.theme.try_borrow().is_ok_and(|t| t.own_list)
    }

    /// Places the list of panel `idx` in the panel's list area.
    fn place_list(&self, idx: usize) {
        let p = &self.panels[idx];
        let list = p.list();
        if list.is_invalid() {
            return;
        }
        let r = p.rects.get().list;
        // SAFETY: valid child HWND. May re-enter (WM_NOTIFY); nothing is borrowed.
        unsafe {
            let _ = MoveWindow(
                list,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                true,
            );
        }
        let column_dpi = self.theme.borrow().column_dpi;
        listview::fit_columns(list, column_dpi, self.ext_after_name());
        self.sync_list_bars(idx);
    }

    /// The own scroll bars of panel `idx` go over the native ones of its list, wherever
    /// those show now, or away: with the list (a console tab has its own bar) and where
    /// own bars are not in use (`own_dark`).
    fn sync_list_bars(&self, idx: usize) {
        let p = &self.panels[idx];
        listscroll::cover(p.bars[0].get(), p.bars[1].get(), self.own_dark());
    }

    /// Text in front of the command line: the active panel's folder and ">".
    fn prompt_text(&self) -> String {
        self.panels[self.active.get()]
            .try_st()
            .and_then(|st| st.shown_path().map(|p| format!("{p}>")))
            .unwrap_or_else(|| ">".to_string())
    }

    /// The width of the prompt's text. Measured again only when the text or the font is
    /// another: the command line is laid out with every step of a resize or a splitter
    /// drag and with every change around the panels, nearly always for the same folder.
    fn prompt_width(&self, theme: &Theme) -> i32 {
        thread_local! {
            /// The text and font (handle and DPI) last measured, and what they gave.
            static LAST: RefCell<(String, isize, u32, i32)> =
                const { RefCell::new((String::new(), 0, 0, 0)) };
        }
        let text = self.prompt_text();
        let font = theme.font.0 as isize;
        LAST.with_borrow_mut(|last| {
            if last.0 != text || last.1 != font || last.2 != theme.dpi {
                let width = measure_text(self.hwnd(), theme, &text);
                *last = (text, font, theme.dpi, width);
            }
            last.3
        })
    }

    /// Places the prompt and the combo box in the command row. The prompt is as wide as
    /// its text, but at most half of the row.
    fn layout_cmd_line(&self) {
        let combo = self.combo.get();
        let row = self.cmd_row.get();
        if combo.is_invalid() || row.right <= row.left {
            return;
        }
        let Ok(theme) = self.theme.try_borrow() else {
            return;
        };
        let pad = scale(TEXT_PADDING, theme.dpi);
        let text_w = self.prompt_width(&theme);
        drop(theme);
        let max_w = (row.right - row.left) / 2;
        let prompt = RECT {
            left: row.left,
            right: row.left + (text_w + 2 * pad).min(max_w),
            ..row
        };
        self.prompt_rect.set(prompt);
        let combo_h = cmdbar::height(combo);
        let x = prompt.right;
        let w = (row.right - pad - x).max(0);
        let y = row.top + ((row.bottom - row.top) - combo_h).max(0) / 2;
        // The height passed to a CBS_DROPDOWN combo includes the dropped list; the
        // closed height follows the font.
        let drop_h = scale(300, self.dpi());
        let target = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + drop_h,
        };
        if self.combo_rect.replace(target) != target {
            // SAFETY: valid child HWND. May re-enter (WM_CTLCOLOR*); nothing is borrowed.
            unsafe {
                let _ = MoveWindow(combo, x, y, w, drop_h, true);
            }
        }
    }

    /// The prompt follows the active panel's folder: re-place the combo if its width changed.
    fn update_prompt(&self) {
        let before = self.prompt_rect.get();
        self.layout_cmd_line();
        let after = self.prompt_rect.get();
        let mut r = self.cmd_row.get();
        r.right = before.right.max(after.right);
        // SAFETY: valid HWND; client coordinates.
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd()), Some(&r), false);
        }
    }

    /// The footer alone, for a change of marks or cursor that leaves the path, the drive
    /// and the tabs as they are.
    fn invalidate_footer(&self, idx: usize) {
        let r = self.panels[idx].rects.get();
        // SAFETY: valid HWND; the rect is in client coordinates.
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd()), Some(&r.footer), false);
        }
    }

    fn invalidate_chrome(&self, idx: usize) {
        let r = self.panels[idx].rects.get();
        // SAFETY: valid HWND; rects are in client coordinates.
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd()), Some(&r.pathbar), false);
            let _ = InvalidateRect(Some(self.hwnd()), Some(&r.footer), false);
            let _ = InvalidateRect(Some(self.hwnd()), Some(&r.drivebar), false);
            let _ = InvalidateRect(Some(self.hwnd()), Some(&r.infobar), false);
        }
        let strip = self.panels[idx].tab_strip.get();
        if !strip.is_invalid() {
            invalidate(strip);
        }
        if idx == self.active.get() {
            self.update_prompt();
        }
        // The shown volume changed (navigation, tab switch): read its label and space.
        let root = self.panels[idx]
            .try_st()
            .and_then(|st| st.shown_path().map(volume_root));
        let cached = self.panels[idx]
            .drive_info
            .try_borrow()
            .ok()
            .map(|i| i.as_ref().map(|i| i.root.clone()));
        if let (Some(root), Some(cached)) = (root, cached)
            && cached.as_deref() != Some(root.as_str())
        {
            self.request_drive_info(idx);
        }
    }

    // ----- drive bar and info bar ----------------------------------------------------

    /// Reads label and free space of panel `idx`'s volume on a worker thread. At most one
    /// read per panel runs at a time; requests during a read are folded into one more.
    fn request_drive_info(&self, idx: usize) {
        let panel = &self.panels[idx];
        if panel.info_busy.get() {
            panel.info_again.set(true);
            return;
        }
        let Some(root) = panel
            .try_st()
            .and_then(|st| st.shown_path().map(volume_root))
        else {
            return;
        };
        // Mark the cache as belonging to this root at once, so repeated chrome
        // invalidations do not start more reads; the values follow.
        {
            let mut info = panel.drive_info.borrow_mut();
            if info.as_ref().is_none_or(|i| i.root != root) {
                *info = Some(DriveInfo {
                    root: root.clone(),
                    label: String::new(),
                    free: 0,
                    total: 0,
                });
            }
        }
        panel.info_busy.set(true);
        let tx = self.info_tx.clone();
        let hwnd_raw = self.hwnd().0 as isize;
        let spawned = std::thread::Builder::new()
            .name("sc-driveinfo".into())
            .spawn(move || {
                let info = drivebar::query(&root).or(Some(DriveInfo {
                    root,
                    label: String::new(),
                    free: 0,
                    total: 0,
                }));
                let _ = tx.send((idx, info));
                post(hwnd_raw, WM_APP_DRIVEINFO, 0, 0);
            });
        if spawned.is_err() {
            panel.info_busy.set(false); // asked again on the next change
        }
    }

    fn on_drive_info(&self, idx: usize, info: Option<DriveInfo>) {
        let panel = &self.panels[idx];
        panel.info_busy.set(false);
        let current = panel
            .try_st()
            .and_then(|st| st.shown_path().map(volume_root));
        if let Some(info) = info
            && current.as_deref() == Some(info.root.as_str())
        {
            *panel.drive_info.borrow_mut() = Some(info);
        } else {
            panel.info_again.set(true); // the panel moved on meanwhile
        }
        let r = panel.rects.get();
        // SAFETY: valid HWND; client coordinates.
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd()), Some(&r.infobar), false);
        }
        if panel.info_again.replace(false) {
            self.request_drive_info(idx);
        }
    }

    /// Drives were added or removed: new drive list, fresh space for both panels.
    fn on_drives_changed(&self) {
        *self.drives.borrow_mut() = drivebar::list_drives();
        for idx in 0..PANELS {
            self.request_drive_info(idx);
            self.invalidate_chrome(idx);
        }
    }

    fn current_slot(&self, idx: usize) -> Option<DriveSlot> {
        let st = self.panels[idx].try_st()?;
        if let Some(place) = st.shown_path().filter(|p| p.is_remote()) {
            let adb =
                sc_core::remote::split_place(place).is_some_and(|(key, _)| key.starts_with("adb-"));
            return Some(if adb { DriveSlot::Adb } else { DriveSlot::Ssh });
        }
        let root = st.shown_path()?.root().to_string();
        if root.starts_with(r"\\") {
            Some(DriveSlot::Network)
        } else {
            root.chars()
                .next()
                .map(|c| DriveSlot::Drive(c.to_ascii_uppercase()))
        }
    }

    fn top_hit(&self, pt: POINT) -> Option<(usize, TopHot)> {
        let dpi = self.dpi();
        for idx in 0..PANELS {
            let r = self.panels[idx].rects.get();
            if contains(&r.drivebar, pt) {
                let drives = self.drives.borrow();
                return drivebar::layout(r.drivebar, &drives, dpi)
                    .into_iter()
                    .find(|(_, rc)| contains(rc, pt))
                    .map(|(slot, _)| (idx, TopHot::Drive(slot)));
            }
            if contains(&r.infobar, pt) {
                let (_, root, up) = drivebar::info_layout(r.infobar, dpi);
                if contains(&root, pt) {
                    return Some((idx, TopHot::Info(InfoButton::Root)));
                }
                if contains(&up, pt) {
                    return Some((idx, TopHot::Info(InfoButton::Up)));
                }
            }
        }
        None
    }

    /// A drive button (or Alt+F1/F2): see `drive_target` for the folder it opens; the
    /// network button asks for a share.
    fn drive_click(&self, idx: usize, slot: DriveSlot) {
        match slot {
            // The network, as in Total Commander: its computers, then their shares.
            DriveSlot::Network => self.go(idx, WPath::network()),
            DriveSlot::Ssh => {
                self.ssh_menu(idx);
                return;
            }
            DriveSlot::Adb => {
                self.adb_button(idx);
                return;
            }
            DriveSlot::Drive(letter) => {
                let other = self.panels[1 - idx]
                    .try_st()
                    .and_then(|st| st.disk_folder());
                let last = self.panels[idx].last_dir.borrow().get(&letter).cloned();
                let target = drive_target(
                    letter,
                    self.current_slot(idx) == Some(slot),
                    other.as_ref(),
                    last.as_ref(),
                );
                self.navigate(
                    idx,
                    target,
                    NavOpts {
                        climb_on_fail: true,
                        ..NavOpts::default()
                    },
                );
            }
        }
        self.activate(idx);
    }

    // ----- navigation ----------------------------------------------------------------

    /// Starts listing `path` in panel `idx`. The current listing stays visible until the
    /// first result arrives (or, for a quiet refresh, until the listing is complete).
    fn navigate(&self, idx: usize, path: WPath, opts: NavOpts) {
        self.leave_console(idx);
        self.cancel_opening(idx);
        let net = path.net_level();
        let archive = if net.is_some() {
            None
        } else {
            self.archive_location(&path)
        };
        let visited = if net == Some(NetLevel::Network) {
            self.visited_computers()
        } else {
            Vec::new()
        };
        let index_slot = IndexSlot::default();
        let request = {
            let hide = self.settings.borrow().hide_attrs();
            if let Some(letter) = drive_letter(&path) {
                self.panels[idx]
                    .last_dir
                    .borrow_mut()
                    .insert(letter, path.clone());
            }
            let mut st = self.panels[idx].st_mut();
            st.model.set_hide_attrs(hide);
            st.generation = self.next_generation();
            st.current.store(st.generation, Ordering::Release);
            st.pending = Some(Pending {
                path: path.clone(),
                archive: archive.clone(),
                index_slot: index_slot.clone(),
                opts,
                entries: Vec::new(),
            });
            st.loading = true;
            st.error = None;
            st.refresh_again = false;
            st.sizing = false; // a new generation stops a running size calculation
            let cancel = st.listing_cancel.renew();
            (
                cancel,
                ListRequest {
                    tag: idx,
                    generation: st.generation,
                    path,
                    current: st.current.clone(),
                },
            )
        };
        let (cancel, request) = request;
        let hwnd_raw = self.hwnd().0 as isize;
        match archive {
            None if request.path.is_remote() => self.spawn_server_listing(request),
            None if net.is_some() => {
                spawn_network_listing(request, visited, self.tx.clone(), hwnd_raw);
            }
            Some(loc) => {
                let password = self.password_for(&loc.archive);
                spawn_archive_listing(
                    request,
                    loc,
                    password,
                    index_slot,
                    cancel,
                    self.tx.clone(),
                    hwnd_raw,
                )
            }
            None => spawn_listing(request, self.tx.clone(), move || {
                post(hwnd_raw, WM_APP_LISTING, 0, 0);
            }),
        }
        self.invalidate_chrome(idx);
    }

    /// The archive location `path` points into, if any. Archives found by extension are
    /// remembered, so later paths below them need no disk access.
    fn archive_location(&self, path: &WPath) -> Option<ArchiveLoc> {
        // An archive on a server is a file like another.
        if path.is_remote() {
            return None;
        }
        let known = self.known_archives.borrow().clone();
        let is_file = |p: &WPath| {
            let w = p.to_extended();
            let os = String::from_utf16_lossy(&w[..w.len().saturating_sub(1)]);
            std::fs::metadata(os).is_ok_and(|m| m.is_file())
        };
        let (archive, inner) = sc_core::archive::split_location(path, &known, &is_file)?;
        self.remember_archive(&archive);
        Some(ArchiveLoc { archive, inner })
    }

    /// Archives entered this session are known; the ones a tab shows, or a restored tab
    /// will show, are never forgotten (their subfolders would read as disk paths).
    fn remember_archive(&self, archive: &WPath) {
        let mut in_use: Vec<WPath> = self.pinned_archives.borrow().clone();
        for panel in &self.panels {
            if let Ok(tabs) = panel.tabs.try_borrow() {
                in_use.extend(
                    tabs.iter()
                        .filter_map(|t| t.archive.as_ref())
                        .map(|l| l.archive.clone()),
                );
            }
        }
        let mut known = self.known_archives.borrow_mut();
        remember_in(&mut known, archive, &|a| in_use.contains(a));
    }

    /// The archive panel `idx` shows, with its index; None outside archives, for one that
    /// cannot be changed (RAR), and until it is read.
    fn writable_panel(
        &self,
        idx: usize,
    ) -> Option<(ArchiveLoc, Arc<sc_core::archive::ArchiveIndex>)> {
        let st = self.panels[idx].st();
        let loc = st.archive.clone()?;
        let ix = st.archive_index.clone()?;
        sc_core::archive::write::is_writable(ix.format).then_some((loc, ix))
    }

    /// `p` is an archive's root or a folder inside it, as far as an index already read
    /// tells (a panel showing the archive has one). The archive is never indexed here: on
    /// the UI thread a large one would freeze the window. Unknown counts as not a folder,
    /// so a typed target without a trailing `\` then names a file, as on disk.
    fn archive_dir_exists(&self, p: &WPath) -> bool {
        let Some(loc) = self.archive_location(p) else {
            return false;
        };
        if loc.inner.is_empty() {
            return true;
        }
        let password = self.password_for(&loc.archive);
        sc_core::archive::cached_index(&loc.archive, password.as_ref())
            .is_some_and(|ix| ix.get(&loc.inner).is_some_and(|e| e.entry.is_dir()))
    }

    /// Inside an archive that cannot be changed: says so and returns true (nothing is changed).
    fn refuse_unless_writable(&self, idx: usize) -> bool {
        if self.refuse_in_network(idx) {
            return true;
        }
        if self.panels[idx].st().archive.is_none() || self.writable_panel(idx).is_some() {
            return false;
        }
        self.set_error(idx, self.not_writable_text(idx));
        true
    }

    /// Why the archive panel `idx` shows cannot be changed.
    fn not_writable_text(&self, idx: usize) -> String {
        not_writable(self.panels[idx].st().archive_index.is_some()).to_string()
    }

    /// The password for writing into `archive`: the one known, else asked for if the change
    /// `needs` it (as far as an index already read tells; the job asks otherwise). None
    /// when the user cancelled the question.
    fn password_for_write(
        &self,
        archive: &WPath,
        needs: &dyn Fn(&sc_core::archive::ArchiveIndex) -> bool,
    ) -> Option<Option<sc_core::archive::Password>> {
        let known = self.password_for(archive);
        if known.is_none()
            && sc_core::archive::cached_index(archive, None).is_some_and(|ix| needs(&ix))
            && !self.ask_password(archive, false)
        {
            return None;
        }
        Some(self.password_for(archive))
    }

    /// Runs `changes` on the archive panel `idx` shows, as a job (progress window, waits for
    /// other work on the archive).
    fn start_archive_edit(
        &self,
        idx: usize,
        loc: &ArchiveLoc,
        changes: Vec<sc_core::archive::change::Change>,
    ) -> Option<u64> {
        let password =
            self.password_for_write(&loc.archive, &|ix| ix.write_needs_password(&changes))?;
        let base = self.panels[idx].st().model.path().cloned()?;
        let spec = JobSpec {
            kind: Kind::Copy,
            sources: Vec::new(),
            source_archive: None,
            password,
            target_archive: None,
            remote: None,
            pack: None,
            archive_edit: Some(sc_core::copy::ArchiveEdit {
                archive: loc.archive.clone(),
                changes,
            }),
            target: Target::Into(base.clone()),
            mask: MaskSet::parse("*.*"),
            mode: OverwriteMode::Ask,
        };
        self.start_copy_job(idx, base, spec, false)
    }

    /// The two folders a compare or synchronization works on: both panels on disk folders
    /// (not archives, search results or a loading tab) and not the same folder.
    fn compare_paths(&self) -> std::result::Result<(WPath, WPath), String> {
        match self.shown_folders() {
            Shown::Folders(l, r) => Ok((l, r)),
            Shown::Loading => Err("Wait until both panels have loaded".to_string()),
            Shown::Refused => {
                Err("Compare works with two folders on disk, neither inside the other".to_string())
            }
        }
    }

    fn shown_folders(&self) -> Shown {
        let mut paths = Vec::new();
        for panel in &self.panels {
            let st = panel.st();
            if st.pending.is_some() {
                return Shown::Loading;
            }
            match st.model.path() {
                Some(p) if st.archive.is_none() && st.feed.is_none() && !p.is_remote() => {
                    paths.push(p.clone())
                }
                _ => return Shown::Refused,
            }
        }
        let r = paths.pop().unwrap_or_else(|| unreachable!());
        let l = paths.pop().unwrap_or_else(|| unreachable!());
        if folders_ok(&l, &r) {
            Shown::Folders(l, r)
        } else {
            Shown::Refused
        }
    }

    fn new_compare_run(&self, left: WPath, right: WPath) -> CompareRun {
        let token = self.next_compare.get();
        self.next_compare.set(token + 1);
        CompareRun {
            left,
            right,
            token,
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// Shift+F2: highlight the differences between the two panels' folders, or stop.
    fn toggle_compare(&self, idx: usize) {
        if self.compare.borrow().is_some() {
            self.compare_off();
            return;
        }
        let (left, right) = match self.compare_paths() {
            Ok(p) => p,
            Err(e) => {
                self.set_error(idx, e);
                return;
            }
        };
        *self.compare.borrow_mut() = Some(self.new_compare_run(left, right));
        self.recompare();
    }

    fn compare_off(&self) {
        if let Some(run) = self.compare.borrow_mut().take() {
            run.cancel.store(true, Ordering::Relaxed);
        }
        for p in &self.panels {
            for t in p.tabs.borrow_mut().iter_mut() {
                t.cmp = None;
            }
            listview::invalidate(p.list());
        }
        self.invalidate_chrome(0);
        self.invalidate_chrome(1);
    }

    /// Compares (again) the folders shown now; off when a panel shows another folder.
    fn recompare(&self) {
        let shown = self.shown_folders();
        let step = match self.compare.borrow().as_ref() {
            Some(run) => compare_step((&run.left, &run.right), &shown),
            None => return,
        };
        let (left, right) = match (step, shown) {
            (CompareStep::Recompute, Shown::Folders(l, r)) => (l, r),
            // A panel is refreshing (after a copy both are): its Done compares again.
            (CompareStep::Keep, _) => return,
            _ => {
                self.compare_off();
                return;
            }
        };
        if let Some(old) = self.compare.borrow_mut().take() {
            old.cancel.store(true, Ordering::Relaxed);
        }
        let run = self.new_compare_run(left.clone(), right.clone());
        let (token, cancel) = (run.token, run.cancel.clone());
        *self.compare.borrow_mut() = Some(run);
        // Folders on both sides: (left name, right name), compared on a worker. Paired the
        // way `compare_level` pairs them, so `Src` and `src` in a case-sensitive folder are
        // never crossed.
        let (mut lmap, mut rmap, pairs) = {
            let (l, r) = (self.panels[0].st(), self.panels[1].st());
            let (lmap, rmap) = compare_level(l.model.entries(), r.model.entries());
            let pairs: Vec<NamePair> = pending_pairs(l.model.entries(), r.model.entries());
            (lmap, rmap, pairs)
        };
        for (i, map) in [(0, &mut lmap), (1, &mut rmap)] {
            if let Some(old) = self.panels[i].st().cmp.as_ref() {
                carry_states(map, old);
            }
        }
        self.panels[0].st_mut().cmp = Some(lmap);
        self.panels[1].st_mut().cmp = Some(rmap);
        for p in &self.panels {
            listview::invalidate(p.list());
        }
        self.invalidate_chrome(0);
        self.invalidate_chrome(1);
        if pairs.is_empty() {
            return;
        }
        let tx = self.cmp_tx.clone();
        let hwnd_raw = self.hwnd().0 as isize;
        let spawned = std::thread::Builder::new()
            .name("sc-compare".into())
            .spawn(move || {
                for (l, r) in pairs {
                    let Some(same) = dirs_same(&left.join(&l), &right.join(&r), &cancel) else {
                        return;
                    };
                    let msg = CmpMsg::Folder {
                        token,
                        left: l,
                        right: r,
                        same,
                    };
                    if tx.send(msg).is_err() {
                        return;
                    }
                    post(hwnd_raw, WM_APP_COMPARE, 0, 0);
                }
            });
        if let Err(e) = spawned {
            self.set_error(self.active.get(), format!("Compare not started: {e}"));
        }
    }

    fn on_compare_msg(&self, msg: CmpMsg) {
        match msg {
            CmpMsg::Folder {
                token,
                left,
                right,
                same,
            } => {
                if self
                    .compare
                    .borrow()
                    .as_ref()
                    .is_none_or(|r| r.token != token)
                {
                    return; // an older run
                }
                let state = if same {
                    CmpState::Same
                } else {
                    CmpState::Differs
                };
                for (i, name) in [(0, left), (1, right)] {
                    let row = {
                        let mut st = self.panels[i].st_mut();
                        if let Some(map) = st.cmp.as_mut() {
                            map.insert(name.clone(), state);
                        }
                        st.model.row_of_name(&name)
                    };
                    if let Some(row) = row {
                        listview::redraw_row(self.panels[i].list(), row);
                    }
                    self.invalidate_footer(i);
                }
            }
            CmpMsg::Sync { token, result } => self.on_sync_compared(token, result),
        }
    }

    /// Ctrl+Shift+F2: compare the two folder trees on a worker, then ask and copy.
    fn start_sync(&self, idx: usize) {
        if self.sync_run.borrow().is_some() {
            return;
        }
        let (left, right) = match self.compare_paths() {
            Ok(p) => p,
            Err(e) => {
                self.set_error(idx, e);
                return;
            }
        };
        let run = self.new_compare_run(left.clone(), right.clone());
        let (token, cancel) = (run.token, run.cancel.clone());
        *self.sync_run.borrow_mut() = Some(run);
        self.set_error(idx, SYNC_STATUS.into());
        let tx = self.cmp_tx.clone();
        let hwnd_raw = self.hwnd().0 as isize;
        let spawned = std::thread::Builder::new()
            .name("sc-sync-compare".into())
            .spawn(move || {
                let result = diff_tree(&left, &right, &cancel);
                if tx.send(CmpMsg::Sync { token, result }).is_ok() {
                    post(hwnd_raw, WM_APP_COMPARE, 0, 0);
                }
            });
        if let Err(e) = spawned {
            *self.sync_run.borrow_mut() = None;
            self.set_error(idx, format!("Synchronize: {e}"));
        }
    }

    fn cancel_sync(&self, _idx: usize) {
        if let Some(run) = self.sync_run.borrow_mut().take() {
            run.cancel.store(true, Ordering::Relaxed);
        }
        self.clear_sync_status();
    }

    /// Removes "Comparing the folders..." from whichever panel shows it (the user may have
    /// switched panels since).
    fn clear_sync_status(&self) {
        for i in 0..PANELS {
            let had = {
                let mut st = self.panels[i].st_mut();
                let had = st.error.as_deref() == Some(SYNC_STATUS);
                if had {
                    st.error = None;
                }
                had
            };
            if had {
                self.invalidate_footer(i);
            }
        }
    }

    fn on_sync_compared(&self, token: u64, result: Option<TreeDiff>) {
        let run = {
            let mut slot = self.sync_run.borrow_mut();
            if slot.as_ref().is_none_or(|r| r.token != token) {
                return; // cancelled
            }
            slot.take()
        };
        self.clear_sync_status();
        let (Some(run), Some(d)) = (run, result) else {
            return;
        };
        if d.to_right().is_empty() && d.to_left().is_empty() {
            let text = wide(&sync_nothing_text(&d));
            // SAFETY: valid HWND and NUL-terminated strings; no borrow is held.
            unsafe {
                crate::util::message_box(
                    Some(self.hwnd()),
                    PCWSTR(text.as_ptr()),
                    APP_TITLE,
                    MB_OK | MB_ICONINFORMATION,
                );
            }
            return;
        }
        let text = wide(&sync_question(&run.left, &run.right, &d));
        // SAFETY: valid HWND and NUL-terminated strings; no borrow is held.
        // No is the default: the question comes when the comparison ends, and an Enter
        // meant for the panel must not start copying.
        let answer = unsafe {
            crate::util::message_box(
                Some(self.hwnd()),
                PCWSTR(text.as_ptr()),
                APP_TITLE,
                MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
            )
        };
        if answer != IDYES {
            return;
        }
        for (idx, sources, from, to) in [
            (0, d.to_right(), &run.left, &run.right),
            (1, d.to_left(), &run.right, &run.left),
        ] {
            if sources.is_empty() {
                continue;
            }
            let spec = JobSpec {
                kind: Kind::Copy,
                sources,
                source_archive: None,
                password: None,
                target_archive: None,
                pack: None,
                archive_edit: None,
                remote: None,
                target: Target::Mirror {
                    from: from.clone(),
                    to: to.clone(),
                },
                mask: MaskSet::parse("*.*"),
                // Times are checked again at copy time: a file saved on the target since
                // the comparison is skipped, not replaced.
                mode: OverwriteMode::OverwriteOlderSync,
            };
            self.start_copy_job(idx, from.clone(), spec, false);
        }
    }

    /// F4 on a file in an archive: starts the editor through an edit session, so a changed copy
    /// is offered to be saved back. False when the panel is not in an
    /// archive that can be changed.
    fn edit_from_archive(
        &self,
        idx: usize,
        editor: &str,
        path: &WPath,
        dir: Option<WPath>,
        inner: &[u16],
    ) -> bool {
        let Some((loc, index)) = self.writable_panel(idx) else {
            return false;
        };
        let temp = std::path::PathBuf::from(path.to_string());
        let archive_file = std::path::PathBuf::from(loc.archive.to_string());
        let (Some(file_stamp), Some(archive_stamp)) = (
            edit_session::stamp(&temp),
            edit_session::stamp(&archive_file),
        ) else {
            return false;
        };
        let id = self.next_edit.get();
        self.next_edit.set(id + 1);
        // The editor's copy stays as long as the program runs, whatever the temp budget.
        archive_temp::TempArea::global().protect(&temp);
        self.edit_sessions.borrow_mut().push(Session {
            id,
            panel: idx,
            archive: loc.archive.clone(),
            inner: inner.to_vec(),
            temp,
            file_stamp,
            archive_stamp,
            encrypted: index
                .get(inner)
                .is_some_and(|e| edit_session::saved_plain(index.format, e.encrypted)),
            state: EditState::Editing,
        });
        let hwnd_raw = self.hwnd().0 as isize;
        self.launch_editor(editor, path, dir, move |exit| {
            post(hwnd_raw, WM_APP_EDIT_DONE, id as usize, exit as isize);
        });
        true
    }

    /// The editor of session `id` ended (or its Done box was closed): ask about a changed
    /// copy; an editor that ended at once gets the Done box first.
    fn on_edit_exit(&self, id: u64, exit: Exit) {
        let (idx, now_changed, names) = {
            let sessions = self.edit_sessions.borrow();
            let Some(s) = sessions.iter().find(|s| s.id == id) else {
                return;
            };
            if !matches!(s.state, EditState::Editing | EditState::WaitingDone) {
                return;
            }
            let changed = edit_session::changed(s, edit_session::stamp(&s.temp));
            (s.panel, changed, edit_session::names(s))
        };
        let set_state = |state| {
            if let Some(s) = self
                .edit_sessions
                .borrow_mut()
                .iter_mut()
                .find(|s| s.id == id)
            {
                s.state = state;
            }
        };
        if now_changed {
            set_state(EditState::Changed);
            self.ask_save_edit(id);
            return;
        }
        match exit {
            Exit::Failed => {
                set_state(EditState::Discarded);
                self.set_error(idx, format!("Cannot start the editor for {}", names.0));
            }
            Exit::AtOnce => {
                set_state(EditState::WaitingDone);
                let hwnd_raw = self.hwnd().0 as isize;
                edit_session::wait_done(names.0, names.1, move || {
                    post(
                        hwnd_raw,
                        WM_APP_EDIT_DONE,
                        id as usize,
                        Exit::Later as isize,
                    );
                });
            }
            Exit::Later => set_state(EditState::Discarded),
        }
    }

    /// "Update f.txt in a.zip?" for a changed session; Yes starts the update job.
    fn ask_save_edit(&self, id: u64) {
        let text = {
            let sessions = self.edit_sessions.borrow();
            let Some(s) = sessions.iter().find(|s| s.id == id) else {
                return;
            };
            let archive_now = edit_session::stamp(&std::path::PathBuf::from(s.archive.to_string()));
            let changed = !s.archive.is_remote() && archive_now != Some(s.archive_stamp);
            edit_session::question(s, changed)
        };
        let text = wide(&text);
        // SAFETY: valid HWND and NUL-terminated strings.
        let answer = unsafe {
            crate::util::message_box(
                Some(self.hwnd()),
                PCWSTR(text.as_ptr()),
                APP_TITLE,
                MB_YESNO | MB_ICONQUESTION,
            )
        };
        if answer == IDYES {
            let reason = self.panels[self.active.get()].st().error.clone();
            if !self.save_edit(id) && self.panels[self.active.get()].st().error == reason {
                self.set_error(
                    self.active.get(),
                    "The edited file could not be put back into its archive".to_string(),
                );
            }
        } else if let Some(s) = self
            .edit_sessions
            .borrow_mut()
            .iter_mut()
            .find(|s| s.id == id)
        {
            s.state = EditState::Discarded;
        }
    }

    /// Starts the job that puts session `id`'s temp copy into its archive. False when it
    /// could not be started (the session stays Changed).
    fn save_edit(&self, id: u64) -> bool {
        use sc_core::archive::change::Change;
        use std::os::windows::fs::MetadataExt;
        let (idx, loc, change) = {
            let sessions = self.edit_sessions.borrow();
            let Some(s) = sessions.iter().find(|s| s.id == id) else {
                return false;
            };
            let Ok(md) = std::fs::metadata(&s.temp) else {
                self.set_error(s.panel, format!("Cannot read {}", s.temp.display()));
                return false;
            };
            let Some(source) = WPath::parse(&s.temp.to_string_lossy()) else {
                return false;
            };
            let loc = ArchiveLoc {
                archive: s.archive.clone(),
                inner: Vec::new(),
            };
            let change = Change::AddFile {
                inner: String::from_utf16_lossy(&s.inner),
                source,
                mtime: md.last_write_time(),
                attrs: md.file_attributes(),
            };
            (s.panel, loc, change)
        };
        let job = if loc.archive.is_remote() {
            let Change::AddFile { source, .. } = &change else {
                return false;
            };
            self.save_to_server(idx, source, &loc.archive)
        } else {
            self.start_archive_edit(idx, &loc, vec![change])
        };
        let Some(job) = job else {
            return false;
        };
        if let Some(s) = self
            .edit_sessions
            .borrow_mut()
            .iter_mut()
            .find(|s| s.id == id)
        {
            s.state = EditState::Saving(job);
        }
        true
    }

    /// Exit with edited copies not saved into their archives: Yes updates them and exits
    /// when that is done, No exits, Cancel stays. True when exit may go on now.
    fn ask_unsaved_edits(&self) -> bool {
        if self.exiting.get() || edit_session::pending(&self.edit_sessions.borrow()) == 0 {
            return true;
        }
        let (unsaved, open): (Vec<u64>, usize) = {
            let sessions = self.edit_sessions.borrow();
            let mut unsaved = Vec::new();
            let mut open = 0;
            for s in sessions.iter() {
                let live = matches!(
                    s.state,
                    EditState::Editing | EditState::WaitingDone | EditState::Changed
                );
                if !live {
                    continue;
                }
                if edit_session::changed(s, edit_session::stamp(&s.temp)) {
                    unsaved.push(s.id);
                } else if s.state != EditState::Changed {
                    open += 1; // the editor (or its Done box) is still up
                }
            }
            (unsaved, open)
        };
        let Some(text) = edit_session::exit_text(unsaved.len(), open) else {
            return true;
        };
        let text = wide(&text);
        let style = if unsaved.is_empty() {
            MB_OKCANCEL | MB_ICONWARNING
        } else {
            MB_YESNOCANCEL | MB_ICONWARNING
        };
        // SAFETY: valid HWND and NUL-terminated strings; no borrow is held.
        let answer = unsafe {
            crate::util::message_box(Some(self.hwnd()), PCWSTR(text.as_ptr()), APP_TITLE, style)
        };
        if answer == IDOK {
            return true;
        }
        if answer == IDNO {
            for s in self.edit_sessions.borrow_mut().iter_mut() {
                if unsaved.contains(&s.id) {
                    s.state = EditState::Discarded;
                }
            }
            return true;
        }
        if answer == IDYES {
            let mut started = false;
            for id in unsaved {
                if let Some(s) = self
                    .edit_sessions
                    .borrow_mut()
                    .iter_mut()
                    .find(|s| s.id == id)
                {
                    s.state = EditState::Changed;
                }
                started |= self.save_edit(id);
            }
            self.exit_after_saves.set(started);
        }
        false
    }

    /// An update job of an edit session finished: Saved, or Changed again so exit asks.
    /// With "Update and exit", closes when the last job is done and every save worked.
    fn on_edit_job_finished(&self, job: u64, done: bool) {
        let mut failed = false;
        for s in self.edit_sessions.borrow_mut().iter_mut() {
            if s.state == EditState::Saving(job) {
                s.state = if done {
                    EditState::Saved
                } else {
                    EditState::Changed
                };
                failed |= !done;
            }
        }
        if !self.exit_after_saves.get() {
            return;
        }
        if failed {
            self.exit_after_saves.set(false); // the job window says why; exit is off
            return;
        }
        let saving = self
            .edit_sessions
            .borrow()
            .iter()
            .any(|s| matches!(s.state, EditState::Saving(_)));
        let other_jobs = self.copy_jobs.borrow().len();
        // SAFETY: no preconditions; a modal dialog of ours disables the main window.
        let enabled =
            unsafe { windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(self.hwnd()) }
                .as_bool();
        match exit_after_update(saving, other_jobs, enabled) {
            ExitStep::Wait => {}
            ExitStep::Exit => {
                self.exit_after_saves.set(false);
                post(self.hwnd().0 as isize, WM_CLOSE, 0, 0);
            }
            ExitStep::GiveUp => {
                self.exit_after_saves.set(false);
                self.set_error(
                    self.active.get(),
                    "The archives were updated. Other work is still open, so the window \
                     stays: close it when you are ready."
                        .to_string(),
                );
            }
        }
    }

    /// Says so and returns true when panel `idx` shows the network or a computer: they
    /// list computers and shares, which no file operation takes.
    fn refuse_in_network(&self, idx: usize) -> bool {
        let net = self.panels[idx]
            .st()
            .model
            .path()
            .is_some_and(|p| p.net_level().is_some());
        if net {
            self.set_error(idx, NETWORK_READ_ONLY_TEXT.to_string());
        }
        net
    }

    /// Computers this session has shown in either panel (tabs and their history), for the
    /// network place: where discovery is off, they are what it can offer.
    fn visited_computers(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for panel in &self.panels {
            let Ok(tabs) = panel.tabs.try_borrow() else {
                continue;
            };
            let paths = tabs.iter().flat_map(|t| {
                t.shown_path()
                    .into_iter()
                    .chain(t.history.iter().map(|(p, _)| p))
            });
            for p in paths {
                if let Some(name) = sc_core::network::computer_of(&p.to_string())
                    && !names.iter().any(|n| n.eq_ignore_ascii_case(&name))
                {
                    names.push(name);
                }
            }
        }
        names
    }

    /// Shows "Archives are read-only" and returns true when panel `idx` is inside one.
    fn refuse_in_archive(&self, idx: usize) -> bool {
        if self.refuse_in_network(idx) || self.refuse_on_server(idx) {
            return true;
        }
        if self.panels[idx].st().archive.is_none() {
            return false;
        }
        self.set_error(idx, read_only_text());
        true
    }

    /// Enter / F3 / F4 on a file inside an archive: extract it into the temp area on a
    /// worker thread, then run, view or edit it (`on_extracted`).
    fn open_from_archive(&self, idx: usize, kind: OpenKind) {
        let Some(loc) = self.panels[idx].st().archive.clone() else {
            return;
        };
        let Some((_, is_dir, name)) = self.cursor_entry(idx) else {
            return;
        };
        if is_dir {
            if kind == OpenKind::View {
                self.set_error(idx, "Folder sizes are not available inside archives".into());
            }
            return;
        }
        let mut inner = loc.inner.clone();
        if !inner.is_empty() {
            inner.push(u16::from(b'\\'));
        }
        inner.extend_from_slice(&name);
        // An encrypted file: the password first (Cancel: nothing happens).
        let encrypted = self.panels[idx]
            .st()
            .archive_index
            .as_ref()
            .and_then(|ix| ix.get(&inner).map(|e| e.encrypted))
            .unwrap_or(false);
        if encrypted
            && self.password_for(&loc.archive).is_none()
            && !self.ask_password(&loc.archive, false)
        {
            return;
        }
        self.start_open(idx, kind, loc.archive, inner, name);
    }

    /// Asks for the password of `archive` and keeps it; false on Cancel (and then the
    /// password, if any, is forgotten).
    fn ask_password(&self, archive: &WPath, wrong: bool) -> bool {
        let name = leaf_name(archive);
        match dialog::password(self.hwnd(), &self.dark, self.dialog_colors(), &name, wrong) {
            Some(password) => {
                self.passwords.borrow_mut().set(archive.clone(), password);
                true
            }
            None => {
                self.passwords.borrow_mut().forget(archive);
                false
            }
        }
    }

    /// Extracts `inner` of `archive` on a worker thread for Enter/F3/F4 (`on_extracted`).
    fn start_open(
        &self,
        idx: usize,
        kind: OpenKind,
        archive: WPath,
        inner: Vec<u16>,
        name: Vec<u16>,
    ) {
        // A new request replaces a waiting one (F3 pressed again, or on another file).
        self.cancel_opening(idx);
        self.set_error(
            idx,
            format!(
                "Extracting {}... (Esc cancels)",
                String::from_utf16_lossy(&name)
            ),
        );
        let token = self.next_generation();
        let ctl = Arc::new(sc_core::copy::file::Control::default());
        self.opening.borrow_mut()[idx] = Some(Opening {
            token,
            generation: self.panels[idx].st().generation,
            ctl: ctl.clone(),
        });
        let tx = self.extract_tx.clone();
        let hwnd_raw = self.hwnd().0 as isize;
        let password = self.password_for(&archive);
        let inner_back = inner.clone();
        archive_temp::extract_for_open(archive, inner, password, ctl, move |result| {
            let _ = tx.send(Extracted {
                panel: idx,
                token,
                kind,
                result,
                name,
                inner: inner_back,
            });
            post(hwnd_raw, WM_APP_EXTRACTED, 0, 0);
        });
    }

    /// A listing failed for want of a password (or with a wrong one): ask for it and list
    /// again; Cancel leaves the panel as it was. False when the failure is something else.
    fn ask_listing_password(&self, idx: usize, hresult: i32) -> bool {
        use sc_core::archive::{
            E_PASSWORD_REQUIRED, E_WRONG_PASSWORD, E_WRONG_PASSWORD_OR_DAMAGED,
        };
        if !matches!(
            hresult,
            E_PASSWORD_REQUIRED | E_WRONG_PASSWORD | E_WRONG_PASSWORD_OR_DAMAGED
        ) {
            return false;
        }
        let failed = {
            let mut st = self.panels[idx].st_mut();
            if st.pending.as_ref().is_none_or(|p| p.archive.is_none()) {
                return false;
            }
            st.loading = false;
            st.pending.take()
        };
        let Some(pending) = failed else {
            return false;
        };
        let Some(loc) = pending.archive.clone() else {
            return false;
        };
        let name = leaf_name(&loc.archive);
        let wrong = hresult != E_PASSWORD_REQUIRED;
        match dialog::password(self.hwnd(), &self.dark, self.dialog_colors(), &name, wrong) {
            Some(password) => {
                self.passwords
                    .borrow_mut()
                    .set(loc.archive.clone(), password);
                self.navigate(idx, pending.path, pending.opts);
            }
            None => {
                self.passwords.borrow_mut().forget(&loc.archive);
                // Nothing shown yet (a tab that started here): the archive's folder.
                if self.panels[idx].st().model.path().is_none()
                    && let Some((folder, _)) = loc.archive.parent()
                {
                    self.go(idx, folder);
                }
                self.invalidate_chrome(idx);
            }
        }
        true
    }

    /// The password known for `archive`, taking over those typed in copy windows first.
    fn password_for(&self, archive: &WPath) -> Option<sc_core::archive::Password> {
        let typed = archive_temp::take_handed_over_passwords();
        if !typed.is_empty() {
            let mut known = self.passwords.borrow_mut();
            for (a, p) in typed {
                known.set(a, p);
            }
        }
        self.passwords.borrow().get(archive)
    }

    /// The file name of the first missing volume of the archive panel `idx` shows.
    fn missing_volume_name(&self, idx: usize) -> Option<String> {
        let st = self.panels[idx].st();
        let missing = st.archive_index.as_ref()?.missing_volume.as_ref()?;
        missing.parent().map(|(_, n)| String::from_utf16_lossy(&n))
    }

    /// Forgets the passwords of archives no tab shows or is about to show.
    fn prune_passwords(&self) {
        let mut shown = Vec::new();
        for panel in &self.panels {
            let Ok(tabs) = panel.tabs.try_borrow() else {
                return; // a tab list is being changed: try again next time
            };
            for t in tabs.iter() {
                shown.extend(t.archive.as_ref().map(|l| l.archive.clone()));
                shown.extend(
                    t.pending
                        .as_ref()
                        .and_then(|p| p.archive.as_ref())
                        .map(|l| l.archive.clone()),
                );
            }
        }
        let gone = self.passwords.borrow_mut().prune(&shown);
        for archive in &gone {
            archive_temp::forget(archive);
            sc_core::archive::forget_password(archive);
        }
    }

    /// Cancels the panel's waiting open-from-archive, if any; true if there was one.
    fn cancel_opening(&self, idx: usize) -> bool {
        let Some(open) = self.opening.borrow_mut()[idx].take() else {
            return false;
        };
        open.ctl.cancel();
        self.panels[idx].st_mut().error = None;
        self.invalidate_chrome(idx);
        true
    }

    fn on_extracted(&self) {
        while let Ok(done) = self.extract_rx.try_recv() {
            let idx = done.panel;
            // Only the panel's current request counts, and only while its tab is still
            // where it was (a late viewer for a file the user has left is a surprise).
            let current = {
                let mut opening = self.opening.borrow_mut();
                let matches = opening[idx].as_ref().is_some_and(|o| o.token == done.token);
                matches.then(|| opening[idx].take()).flatten()
            };
            let Some(open) = current else {
                continue;
            };
            self.panels[idx].st_mut().error = None;
            self.invalidate_chrome(idx);
            if open.generation != self.panels[idx].st().generation {
                continue;
            }
            let shown = String::from_utf16_lossy(&done.name);
            let path = match done.result {
                Ok(path) => path,
                Err(sc_core::copy::file::E_ABORTED) => continue,
                Err(
                    hr @ (sc_core::archive::E_PASSWORD_REQUIRED
                    | sc_core::archive::E_WRONG_PASSWORD
                    | sc_core::archive::E_WRONG_PASSWORD_OR_DAMAGED),
                ) => {
                    // Ask (again) and start over; Cancel ends it here.
                    let archive = self.panels[idx]
                        .st()
                        .archive
                        .as_ref()
                        .map(|l| l.archive.clone());
                    if let Some(archive) = archive
                        && self.ask_password(&archive, hr != sc_core::archive::E_PASSWORD_REQUIRED)
                    {
                        self.start_open(idx, done.kind, archive, done.inner, done.name);
                    }
                    continue;
                }
                Err(sc_core::archive::E_MEMORY_LIMIT) => {
                    let dict = self.panels[idx]
                        .st()
                        .archive_index
                        .as_ref()
                        .map_or(0, |ix| ix.max_dictionary);
                    let text = sc_core::archive::memory_limit_text(dict);
                    self.set_error(idx, format!("Cannot open {shown}: {text}"));
                    continue;
                }
                Err(sc_core::archive::E_VOLUME_MISSING)
                    if self.missing_volume_name(idx).is_some() =>
                {
                    let missing = self.missing_volume_name(idx).unwrap_or_default();
                    self.set_error(
                        idx,
                        format!("Cannot open {shown}: Volume missing: {missing}"),
                    );
                    continue;
                }
                Err(hr) => {
                    let text = self
                        .take_reason(done.token)
                        .unwrap_or_else(|| hresult_text(hr));
                    self.set_error(idx, format!("Cannot open {shown}: {}", text.trim_end()));
                    continue;
                }
            };
            let dir = path.parent().map(|(d, _)| d);
            match done.kind {
                OpenKind::Run => {
                    // A program from an archive runs only when the user says so: the zone
                    // mark copied from the archive may be missing (the archive had none, or
                    // writing it failed), and then Windows would not warn.
                    // (By the name it has here, too: the copy's may differ.)
                    if runs_code(&shown) || runs_code(&leaf_name(&path)) {
                        use sc_core::archive::extract::{MarkOfTheWeb, mark_of_the_web};
                        let archive = self.panels[idx]
                            .st()
                            .archive
                            .as_ref()
                            .map(|l| l.archive.clone());
                        let unmarked = archive
                            .is_some_and(|a| mark_of_the_web(&a, &path) == MarkOfTheWeb::Missing);
                        if !self.confirm_run_from_archive(&shown, unmarked) {
                            continue;
                        }
                    }
                    shell_open(path.clone(), dir.unwrap_or_else(|| path.clone()))
                }
                OpenKind::View => {
                    if let Err(msg) = self.view_file(&path) {
                        self.set_error(idx, format!("Cannot view {shown}: {msg}"));
                    }
                }
                OpenKind::Edit => {
                    let editor = self.settings.borrow().editor.clone();
                    if self.edit_from_server(idx, &editor, &path, dir.clone(), &done.inner) {
                        continue;
                    }
                    if !self.edit_from_archive(idx, &editor, &path, dir.clone(), &done.inner) {
                        self.run_editor(editor, &path, dir);
                        self.set_error(idx, "Edited copy is not saved into the archive".into());
                    }
                }
            }
        }
    }

    /// Ctrl+PgDn: open the file under the cursor as an archive whatever its extension
    /// (the listing reports "not an archive" when its content is not one).
    fn enter_archive_by_content(&self, idx: usize) {
        let Some((path, is_dir, _)) = self.cursor_entry(idx) else {
            return;
        };
        if is_dir || self.panels[idx].st().archive.is_some() {
            return;
        }
        self.remember_archive(&path);
        self.go(idx, path);
    }

    fn go(&self, idx: usize, path: WPath) {
        self.navigate(idx, path, NavOpts::default());
    }

    fn on_list_event(&self, ev: ListEvent) {
        let idx = ev.tag();
        if idx >= PANELS || ev.generation() != self.panels[idx].st().generation {
            return; // stale: the user has navigated elsewhere since
        }
        let panel = &self.panels[idx];
        let list = panel.list();
        match ev {
            ListEvent::Batch { entries, .. } => {
                let pending = {
                    let mut st = panel.st_mut();
                    match st.pending.as_mut() {
                        // Quiet refresh: collect everything, swap once at the end.
                        Some(p) if p.opts.quiet => {
                            p.entries.extend(entries);
                            return;
                        }
                        Some(_) => st.pending.take().map(|p| (p, entries)),
                        None => {
                            drop(st);
                            self.append_batch(idx, entries);
                            None
                        }
                    }
                };
                if let Some((pending, entries)) = pending {
                    self.start_showing(idx, pending, entries);
                }
            }
            ListEvent::Done { .. } => {
                let pending = panel.st_mut().pending.take();
                if let Some(mut pending) = pending {
                    let entries = std::mem::take(&mut pending.entries);
                    self.start_showing(idx, pending, entries);
                }
                let (remarked, again) = {
                    let mut st = panel.st_mut();
                    st.loading = false;
                    let remarked = match st.marks_after_load.take() {
                        Some(marks) => {
                            st.model.mark_names(&marks);
                            true
                        }
                        None => false,
                    };
                    (remarked, std::mem::take(&mut st.refresh_again))
                };
                if remarked {
                    listview::invalidate(list);
                }
                let empty_network = {
                    let st = panel.st();
                    st.model.path().and_then(|p| p.net_level()) == Some(NetLevel::Network)
                        && st.model.entries().is_empty()
                };
                if empty_network {
                    self.set_error(idx, NETWORK_EMPTY_TEXT.to_string());
                }
                self.focus_pending_name(idx);
                let top = {
                    let mut st = panel.st_mut();
                    st.focus_after_load = None;
                    st.top_after_load.take()
                };
                if let Some(top) = top {
                    listview::scroll_to_top(list, top);
                }
                if again {
                    self.refresh(idx);
                }
                if self.compare.borrow().is_some() {
                    self.recompare();
                }
            }
            ListEvent::Failed { hresult, .. } if self.ask_listing_password(idx, hresult) => {}
            ListEvent::Failed {
                hresult,
                generation,
                ..
            } => {
                let message = self
                    .take_reason(generation)
                    .unwrap_or_else(|| hresult_text(hresult));
                let next = {
                    let mut st = panel.st_mut();
                    st.loading = false;
                    let failed = st.pending.take();
                    let target = failed
                        .as_ref()
                        .map(|p| p.path.clone())
                        .or_else(|| st.model.path().cloned())
                        .map(|x| x.to_string())
                        .unwrap_or_default();
                    st.error = Some(format!("Cannot read {target}: {}", message.trim_end()));
                    match failed {
                        // The shown folder was deleted or renamed: climb to the nearest
                        // parent that still exists, like Total Commander.
                        Some(p) if p.opts.climb_on_fail && is_gone(hresult) => {
                            p.path.parent().map(|(parent, _)| {
                                (
                                    parent,
                                    NavOpts {
                                        climb_on_fail: true,
                                        ..NavOpts::default()
                                    },
                                )
                            })
                        }
                        // Nothing shown yet (start-up path is gone): fall back to the
                        // drive root, then to C:\. Never retry the same path.
                        // A server that did not answer: Ctrl+R tries again.
                        Some(p) if st.model.path().is_none() && p.path.is_remote() => {
                            st.lazy = Some((p.path, NavOpts::default()));
                            None
                        }
                        Some(p) if st.model.path().is_none() => {
                            let root = p.path.root();
                            let next = if root != p.path {
                                Some(root)
                            } else {
                                WPath::parse(r"C:\").filter(|c| *c != p.path)
                            };
                            next.map(|n| (n, NavOpts::default()))
                        }
                        _ => None,
                    }
                };
                if let Some((path, opts)) = next {
                    let keep = panel.st_mut().error.take();
                    self.navigate(idx, path, opts);
                    panel.st_mut().error = keep;
                }
            }
        }
        self.invalidate_chrome(idx);
    }

    /// More entries of the directory already on screen (streaming load).
    fn append_batch(&self, idx: usize, entries: Vec<Entry>) {
        let panel = &self.panels[idx];
        let list = panel.list();
        let cursor_row = listview::cursor(list);
        let (count, follow) = {
            let mut st = panel.st_mut();
            let cursor_entry = cursor_row.and_then(|r| st.model.entry_index(r));
            st.model.append(entries);
            let follow = cursor_entry
                .filter(|_| cursor_row != Some(0))
                .and_then(|e| st.model.row_of_entry(e));
            (st.model.row_count(), follow)
        };
        listview::set_count(list, count, true);
        if !self.focus_pending_name(idx)
            && let Some(row) = follow
        {
            listview::set_cursor(list, row);
        }
    }

    /// First result of a navigation (or the complete result of a quiet refresh):
    /// swap in the new directory and make sure it is being watched.
    fn start_showing(&self, idx: usize, pending: Pending, entries: Vec<Entry>) {
        let panel = &self.panels[idx];
        let quiet = pending.opts.quiet;
        let old_cursor = listview::cursor(panel.list());
        let fallback_row = if pending.opts.keep_live {
            old_cursor.or(pending.opts.fallback_row)
        } else {
            pending.opts.fallback_row
        };
        let (count, rewatch) = {
            let mut st = panel.st_mut();
            let rewatch = pending.archive.is_none()
                && st
                    .watcher
                    .as_ref()
                    .is_none_or(|w| *w.path() != pending.path);
            if pending.archive.is_some() {
                st.watcher = None;
            }
            st.archive = pending.archive.clone();
            st.archive_index = if pending.archive.is_some() {
                pending
                    .index_slot
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
                    .or_else(|| st.archive_index.take())
            } else {
                None
            };
            if !quiet {
                st.feed = None;
                st.filter_mode = false;
                st.model.clear_dir_sizes();
                st.cmp = None;
                if !st.model.filter_text().is_empty() {
                    st.model.set_filter("");
                }
                // History: remember where the cursor was in the folder we leave.
                let leaving = st.name_at(old_cursor);
                let pos = st.hist_pos;
                if let Some(entry) = st.history.get_mut(pos) {
                    entry.1 = leaving;
                }
                match pending.opts.history_index {
                    Some(i) if i < st.history.len() => st.hist_pos = i,
                    _ => {
                        let same = st.history.get(pos).is_some_and(|(p, _)| *p == pending.path);
                        if !same {
                            let keep = if st.history.is_empty() { 0 } else { pos + 1 };
                            st.history.truncate(keep);
                            st.history.push((pending.path.clone(), None));
                            // Bound memory for very long sessions.
                            if st.history.len() > MAX_HISTORY {
                                st.history.remove(0);
                            }
                            st.hist_pos = st.history.len() - 1;
                        }
                    }
                }
            }
            let same_folder = st.model.path() == Some(&pending.path);
            if refresh_found_nothing_new(&pending.opts, same_folder, st.model.entries(), &entries) {
                // The panel is right as it stands: its rows, marks, cursor and scroll
                // stay untouched, with no sort and no repaint of the list. Only a name the
                // caller asked for gets the cursor (when the listing is done).
                st.focus_after_load = pending.opts.focus;
                st.marks_after_load = pending.opts.marks;
                (None, rewatch)
            } else {
                let (focus, marks) = restore_after(
                    pending.opts.focus,
                    pending.opts.keep_live,
                    same_folder,
                    st.name_at(old_cursor),
                    st.model.marked_names(),
                );
                st.model.reset(pending.path, entries);
                st.focus_after_load = focus;
                st.marks_after_load = pending.opts.marks.or(marks);
                st.top_after_load = pending.opts.scroll_top;
                (Some(st.model.row_count()), rewatch)
            }
        };
        if let Some(count) = count {
            self.update_tab_title(idx, panel.active_tab.get());
            let list = panel.list();
            listview::set_count(list, count, quiet);
            if !self.focus_pending_name(idx) && count > 0 {
                let row = if quiet {
                    fallback_row.unwrap_or(0).min(count - 1)
                } else {
                    0
                };
                listview::set_cursor(list, row);
            }
        }
        if rewatch {
            self.start_watcher(idx);
        }
        self.prune_passwords();
    }

    /// How closely the folder of a tab on screen is watched now: less while another
    /// program is in front.
    fn watch_pace(&self) -> Pace {
        // SAFETY: plain query of this thread's active window.
        if unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow() }.is_invalid() {
            Pace::Background
        } else {
            Pace::Live
        }
    }

    fn start_watcher(&self, idx: usize) {
        let id = self.next_watch_id.get() + 1;
        self.next_watch_id.set(id);
        let path = {
            let mut st = self.panels[idx].st_mut();
            let path = st.model.path();
            let net = path.is_some_and(|p| p.net_level().is_some() || p.is_remote());
            if st.feed.is_some() || st.archive.is_some() || net {
                st.watcher = None;
                return;
            }
            match st.model.path().cloned() {
                Some(p) => p,
                None => return,
            }
        };
        let hwnd_raw = self.hwnd().0 as isize;
        let watcher = watcher::watch(path, move || {
            post(hwnd_raw, WM_APP_DIRCHANGED, idx, id as isize);
        });
        if let Some(w) = &watcher {
            w.set_pace(self.watch_pace());
        }
        let mut st = self.panels[idx].st_mut();
        st.watch_id = id;
        // Dropping the old watcher stops its thread.
        st.watcher = watcher;
    }

    fn on_dir_changed(&self, idx: usize, watch_id: u64) {
        if idx >= PANELS {
            return;
        }
        self.request_drive_info(idx);
        {
            let panel = &self.panels[idx];
            let active = panel.active_tab.get();
            let mut tabs = panel.tabs.borrow_mut();
            let Some(pos) = tabs.iter().position(|t| t.watch_id == watch_id) else {
                return; // from a watcher we already replaced
            };
            if pos != active {
                tabs[pos].needs_refresh = true; // handled when the tab is shown again
                return;
            }
            let st = &mut tabs[pos];
            if st.pending.is_some() {
                st.refresh_again = true;
                return;
            }
        }
        self.refresh(idx);
    }

    /// Moves the cursor to the remembered name if it has arrived. Returns true if moved.
    fn focus_pending_name(&self, idx: usize) -> bool {
        let panel = &self.panels[idx];
        let row = {
            let mut st = panel.st_mut();
            let row = st
                .focus_after_load
                .as_ref()
                .and_then(|n| st.model.row_of_name(n));
            if row.is_some() {
                st.focus_after_load = None;
            }
            row
        };
        match row {
            Some(row) => {
                listview::set_cursor(panel.list(), row);
                true
            }
            None => false,
        }
    }

    fn open_cursor(&self, idx: usize) {
        enum Action {
            Up,
            Enter(WPath),
            EnterArchive(WPath),
            Open(WPath, WPath),
            OpenArchived,
            OpenRemote,
        }
        let panel = &self.panels[idx];
        let row = listview::cursor(panel.list());
        let action = {
            let st = panel.st();
            let (Some(row), Some(base)) = (row, st.model.path()) else {
                return;
            };
            match st.model.row(row) {
                Some(Row::Parent) => Action::Up,
                Some(Row::Entry(_, e)) if e.is_dir() => Action::Enter(base.join(&e.name)),
                Some(Row::Entry(..)) if base.is_remote() => Action::OpenRemote,
                Some(Row::Entry(_, e)) if st.archive.is_some() && !e.is_dir() => {
                    Action::OpenArchived
                }
                Some(Row::Entry(_, e))
                    if st.archive.is_none()
                        && sc_core::archive::detect_by_name(&e.name).is_some() =>
                {
                    Action::EnterArchive(base.join(&e.name))
                }
                Some(Row::Entry(_, e)) => Action::Open(base.join(&e.name), base.clone()),
                None => return,
            }
        };
        match action {
            Action::Up => self.go_up(idx),
            Action::Enter(target) => self.go(idx, target),
            Action::EnterArchive(archive) => {
                // The row says it is a file: no need to ask the disk again (which can stall
                // on a slow share) before listing it as an archive.
                self.remember_archive(&archive);
                self.go(idx, archive);
            }
            Action::OpenArchived => self.open_from_archive(idx, OpenKind::Run),
            Action::OpenRemote => self.open_from_server(idx, OpenKind::Run),
            Action::Open(file, base) => {
                if let Some(problem) = shell_path_problem(file.as_wide()) {
                    self.set_error(idx, format!("Cannot open: {problem}"));
                    return;
                }
                // In a search feed the name is relative: use the file's own folder.
                let dir = file.parent().map_or(base, |(d, _)| d);
                shell_open(file, dir)
            }
        }
    }

    fn go_up(&self, idx: usize) {
        let feed_root = {
            let st = self.panels[idx].st();
            st.feed.as_ref().and(st.model.path().cloned())
        };
        if let Some(root) = feed_root {
            self.go(idx, root); // leave the search results for their root folder
            return;
        }
        // Above a share root its computer, above a computer the network (`WPath::up`).
        let up = self.panels[idx].st().model.path().and_then(|p| p.up());
        if let Some((parent, name)) = up {
            self.navigate(
                idx,
                parent,
                NavOpts {
                    focus: Some(name),
                    ..NavOpts::default()
                },
            );
        }
    }

    fn go_root(&self, idx: usize) {
        let root = self.panels[idx]
            .st()
            .model
            .path()
            .filter(|p| !p.is_root())
            .map(|p| p.root());
        if let Some(root) = root {
            self.go(idx, root);
        }
    }

    /// Re-lists the shown folder without visible flicker: cursor, marks and scroll
    /// position are kept. `focus` overrides the name to put the cursor on.
    fn refresh_focus(&self, idx: usize, focus: Option<Vec<u16>>) {
        if self.panels[idx].st().feed.is_some() {
            self.refresh_feed(idx, focus);
            return;
        }
        let panel = &self.panels[idx];
        let cursor = listview::cursor(panel.list());
        if !refresh_may_start(panel.st().pending.as_ref().map(|p| p.opts.quiet)) {
            return;
        }
        let shown = panel.st().model.path().cloned();
        let Some(path) = shown else {
            let waiting = panel.st().lazy.as_ref().map(|(p, _)| p.clone());
            if let Some(path) = waiting.filter(WPath::is_remote) {
                self.navigate(idx, path, NavOpts::default());
            }
            return;
        };
        self.navigate(
            idx,
            path,
            NavOpts {
                focus,
                keep_live: true,
                quiet: true,
                climb_on_fail: true,
                fallback_row: cursor,
                ..NavOpts::default()
            },
        );
    }

    fn refresh(&self, idx: usize) {
        self.refresh_focus(idx, None);
    }

    /// Ctrl+R, Show > Refresh: lists the folder again and asks the shell again about the
    /// icons of special folders (a `desktop.ini` may have changed).
    fn reread(&self, idx: usize) {
        if let Ok(mut icons) = self.icons.try_borrow_mut()
            && let Some(icons) = icons.as_mut()
        {
            icons.forget_special_folders();
        }
        self.refresh(idx);
    }

    fn set_sort_column(&self, idx: usize, column: usize) {
        let Some(key) = SortKey::from_column(column) else {
            return;
        };
        let panel = &self.panels[idx];
        let list = panel.list();
        let cursor = listview::cursor(list);
        let (spec, row) = {
            let mut st = panel.st_mut();
            let old = st.model.sort();
            let spec = SortSpec {
                key,
                descending: if old.key == key {
                    !old.descending
                } else {
                    key.default_descending()
                },
            };
            let cursor_entry = cursor.and_then(|r| st.model.entry_index(r));
            st.model.set_sort(spec);
            (spec, cursor_entry.and_then(|e| st.model.row_of_entry(e)))
        };
        listview::set_sort_arrow(list, spec.key.column(), spec.descending);
        listview::invalidate(list);
        if let Some(row) = row {
            listview::set_cursor(list, row);
        }
    }

    fn activate(&self, idx: usize) {
        self.active.set(idx);
        let list = self.focus_hwnd(idx);
        // SAFETY: valid child HWND. NM_SETFOCUS (a console's note) updates the path bars.
        unsafe {
            let _ = SetFocus(Some(list));
        }
    }

    fn drive_menu(&self, idx: usize) {
        let hwnd = self.hwnd();
        let current_root = self.panels[idx].st().shown_path().map(|p| p.root());
        // SAFETY: no preconditions.
        let mask = unsafe { GetLogicalDrives() };
        // SAFETY: menu handle is destroyed below on every path.
        let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
            return;
        };
        for i in 0..26u32 {
            if mask & (1 << i) == 0 {
                continue;
            }
            let letter = char::from(b'A' + i as u8);
            let root = format!("{letter}:\\");
            let root_w = wide(&root);
            // SAFETY: NUL-terminated root path. GetDriveTypeW does not touch the media.
            let kind = match unsafe { GetDriveTypeW(PCWSTR(root_w.as_ptr())) } {
                2 => "Removable",
                3 => "Local disk",
                4 => "Network",
                5 => "CD/DVD",
                6 => "RAM disk",
                _ => "",
            };
            let label = wide(&format!("{letter}:\t{kind}"));
            let checked = current_root
                .as_ref()
                .is_some_and(|r| r.to_string().eq_ignore_ascii_case(&root));
            let flags = if checked {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            };
            // SAFETY: valid menu; label outlives the call (the menu copies the text).
            unsafe {
                let _ = AppendMenuW(menu, flags, (i + 1) as usize, PCWSTR(label.as_ptr()));
            }
        }
        const SSH: i32 = 27;
        // SAFETY: valid menu and static text.
        unsafe {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, SSH as usize, w!("SSH and consoles..."));
        }
        let bar = self.panels[idx].rects.get().drivebar;
        let mut pt = POINT {
            x: bar.left,
            y: bar.bottom,
        };
        // SAFETY: valid HWND and menu. TrackPopupMenu runs a modal loop that re-enters
        // wndproc; no RefCell borrow is held here.
        let cmd = unsafe {
            let _ = ClientToScreen(hwnd, &mut pt);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN,
                pt.x,
                pt.y,
                None,
                hwnd,
                None,
            )
            .0;
            let _ = DestroyMenu(menu);
            cmd
        };
        if (1..=26).contains(&cmd) {
            let letter = char::from(b'A' + (cmd - 1) as u8);
            // The same folder as the drive's button would open (it activates the panel).
            self.drive_click(idx, DriveSlot::Drive(letter));
            return;
        }
        if cmd == SSH {
            self.ssh_menu(idx);
            return;
        }
        self.activate(idx);
    }

    /// Records the window frame while it is in the normal (not minimized/maximized) state.
    fn remember_normal_rect(&self) {
        let hwnd = self.hwnd();
        // SAFETY: valid HWND (or null during creation: the calls then just fail).
        unsafe {
            if hwnd.is_invalid() || IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() {
                return;
            }
            let mut rc = RECT::default();
            if GetWindowRect(hwnd, &mut rc).is_ok() {
                self.normal_rect.set(Some(rc));
            }
        }
    }

    /// Current window position for the settings file.
    fn window_placement(&self) -> Option<WindowPlacement> {
        let rc = self.normal_rect.get()?;
        let hwnd = self.hwnd();
        // SAFETY: valid HWND; wp is sized correctly.
        let maximized = unsafe {
            if IsIconic(hwnd).as_bool() {
                // Minimized: was it maximized before?
                let mut wp = WINDOWPLACEMENT {
                    length: size_of::<WINDOWPLACEMENT>() as u32,
                    ..Default::default()
                };
                GetWindowPlacement(hwnd, &mut wp).is_ok()
                    && wp.flags.contains(WPF_RESTORETOMAXIMIZED)
            } else {
                IsZoomed(hwnd).as_bool()
            }
        };
        Some(WindowPlacement {
            left: rc.left,
            top: rc.top,
            right: rc.right,
            bottom: rc.bottom,
            maximized,
        })
    }

    /// Saves the settings with the current panels and window, now and on this thread: for
    /// the end of the program and where the caller needs to know. Anything still waiting
    /// to be saved by `save_settings_soon` is written first, so that nothing older lands
    /// on top of this. A failure is shown in the active panel and kept for the About box;
    /// the caller gets it too.
    fn save_settings(&self) -> std::io::Result<()> {
        if let Some(Some(saver)) = self.saver.get() {
            saver.flush();
        }
        let Some((settings, file)) = self.settings_to_save() else {
            return Ok(());
        };
        let saved = settings.save(&file);
        if let Err(e) = &saved {
            self.show_save_failure(format!("Settings not saved: {e}"));
        }
        saved
    }

    /// Saves the settings like `save_settings`, but on another thread: a write with its
    /// flush to the disk is a pause one can feel on a slow drive, and this follows every
    /// copy and every command. A failure is shown when it is known.
    fn save_settings_soon(&self) {
        let Some((settings, file)) = self.settings_to_save() else {
            return;
        };
        let saver = self.saver.get_or_init(|| {
            let hwnd_raw = self.hwnd().0 as isize;
            let failure = self.save_failure.clone();
            sc_core::settings::Saver::new(move |e| {
                *failure
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some(format!("Settings not saved: {e}"));
                post(hwnd_raw, WM_APP_SETTINGS_FAILED, 0, 0);
            })
        });
        match saver {
            Some(saver) => saver.save_later(settings, &file),
            // No thread to be had: saved here, as before there was one.
            None => {
                if let Err(e) = settings.save(&file) {
                    self.show_save_failure(format!("Settings not saved: {e}"));
                }
            }
        }
    }

    fn show_save_failure(&self, text: String) {
        self.set_error(self.active.get(), text.clone());
        *self.settings_error.borrow_mut() = Some(text);
    }

    /// Brings the settings up to date with the panels and the window, and gives a copy to
    /// save with the file it goes to; None when the settings have no file.
    fn settings_to_save(&self) -> Option<(Settings, std::path::PathBuf)> {
        let sessions = [self.panel_session(0), self.panel_session(1)];
        let placement = self.window_placement();
        let mut s = self.settings.borrow_mut();
        // Keep the single-path keys too (readable, and a fallback for older builds).
        let active_path = |p: &PanelSession| {
            p.tabs
                .get(p.active)
                .map(|t| t.path.clone())
                .unwrap_or_default()
        };
        s.left_path = active_path(&sessions[0]);
        s.right_path = active_path(&sessions[1]);
        let [left, right] = sessions;
        s.left_tabs = left;
        s.right_tabs = right;
        if placement.is_some() {
            s.window = placement;
        }
        if let Some(p) = viewer::placement() {
            s.viewer = Some(p);
        }
        let loc = self.settings_location.as_ref()?;
        Some((s.clone(), loc.file.clone()))
    }

    // ----- keyboard ------------------------------------------------------------------

    /// TC-style keys in a file list. Returns true if the key was handled (the list view
    /// then does not see it).
    fn on_list_key(&self, idx: usize, vk: VIRTUAL_KEY, alt: bool) -> bool {
        let ctrl = key_down(VK_CONTROL);
        let shift = key_down(VK_SHIFT);
        let list = self.panels[idx].list();
        let plain = !ctrl && !alt;
        if self.panels[idx].st().filter_mode && plain {
            match vk {
                VK_ESCAPE => {
                    self.set_filter(idx, None);
                    return true;
                }
                VK_BACK => {
                    let mut text = self.panels[idx].st().model.filter_text().to_string();
                    text.pop();
                    self.set_filter(idx, Some(text));
                    return true;
                }
                _ => {}
            }
        }
        let chord = Chord {
            ctrl,
            alt,
            shift,
            vk: vk.0,
        };
        match vk {
            _ if ctrl && alt && !shift && is_char_key(vk) => self.quick_search_key(idx, vk),
            VK_TAB if plain => {
                self.activate(1 - idx);
                true
            }
            VK_RETURN if plain => {
                // TC: with text in the command line, Enter in the panel runs it.
                let line = self.cmd_text();
                if line.trim().is_empty() {
                    self.open_cursor(idx);
                } else {
                    self.run_command(&line, shift);
                }
                true
            }
            VK_SPACE if plain && !self.cmd_text().is_empty() => {
                self.cmd_type_char(u16::from(b' '));
                true
            }
            VK_SPACE if plain => {
                if let Some(row) = listview::cursor(list) {
                    self.toggle_mark(idx, row);
                }
                true
            }
            VK_BACK if plain => {
                let mut text = self.cmd_text();
                if text.pop().is_some() {
                    cmdbar::set_text(self.combo.get(), &text);
                } else {
                    self.go_up(idx);
                }
                true
            }
            VK_ESCAPE if plain && !shift && self.opening.borrow()[idx].is_some() => {
                self.cancel_opening(idx);
                true
            }
            VK_ESCAPE if plain && !shift && self.sync_run.borrow().is_some() => {
                self.cancel_sync(idx);
                true
            }
            VK_ESCAPE if plain && !shift && !self.cmd_text().is_empty() => {
                cmdbar::set_text(self.combo.get(), "");
                true
            }
            VK_INSERT if plain && !shift => {
                if let Some(row) = listview::cursor(list) {
                    self.toggle_mark(idx, row);
                    let count = self.panels[idx].st().model.row_count();
                    if row + 1 < count {
                        listview::set_cursor(list, row + 1);
                    }
                }
                true
            }
            // Shift+Up/Down marks the row being left; the list view then moves the cursor.
            VK_UP | VK_DOWN if shift && plain => {
                if let Some(row) = listview::cursor(list) {
                    self.toggle_mark(idx, row);
                }
                false
            }
            // The other keys are the user's to choose. Ctrl+Num +, also with Shift, never gets
            // to the list control, which would fit the widths of the columns.
            _ => self.run_hotkey(idx, chord) || (ctrl && vk == VK_ADD),
        }
    }

    /// Runs the command that has the key. Returns true if the key is a hotkey, also one
    /// that was taken off: the control must not do something of its own with it.
    fn run_hotkey(&self, idx: usize, chord: Chord) -> bool {
        // The borrow ends here: the command may open the configuration window.
        let found = self.keymap.borrow().find(chord);
        match found {
            Found::Command(name) => {
                if let Some(what) = commands::internal(name) {
                    self.run_internal(idx, what);
                }
                true
            }
            Found::Freed => true,
            Found::None => false,
        }
    }

    fn toggle_mark(&self, idx: usize, row: usize) {
        let panel = &self.panels[idx];
        panel.st_mut().model.toggle_mark(row);
        listview::redraw_row(panel.list(), row);
        self.invalidate_footer(idx);
    }

    fn change_marks(&self, idx: usize, f: impl FnOnce(&mut PanelModel)) {
        let panel = &self.panels[idx];
        f(&mut panel.st_mut().model);
        listview::invalidate(panel.list());
        self.invalidate_footer(idx);
    }

    // ----- M5: viewer, editor, quick filter, folder sizes, settings -------------------

    /// Entry under the cursor as (full path, is_dir, name as listed).
    fn cursor_entry(&self, idx: usize) -> Option<(WPath, bool, Vec<u16>)> {
        let panel = &self.panels[idx];
        let row = listview::cursor(panel.list())?;
        let st = panel.st();
        let base = st.model.path()?;
        match st.model.row(row)? {
            Row::Entry(_, e) => Some((base.join(&e.name), e.is_dir(), e.name.to_vec())),
            Row::Parent => None,
        }
    }

    /// Ctrl+Shift+F3: compare two files by content. The two marked files of the active
    /// panel; else the file under the cursor here and the one under the cursor (or with the
    /// same name) in the other panel, the left panel's on the left.
    fn compare_files(&self, idx: usize) {
        let on_disk = |i: usize| {
            let st = self.panels[i].st();
            st.archive.is_none() && st.feed.is_none()
        };
        let hint = "Compare: mark two files, or mark one and put the cursor on the other, or put the cursor on a file in each panel";
        if !on_disk(idx) {
            self.set_error(idx, "Compare works with files on disk".into());
            return;
        }
        let marked: Vec<WPath> = {
            let st = self.panels[idx].st();
            let names = st.model.marked_names();
            match st.model.path() {
                Some(base) => st
                    .model
                    .entries()
                    .iter()
                    .filter(|e| names.contains(&e.name))
                    .map(|e| (base.join(&e.name), e.is_dir()))
                    .filter(|(_, dir)| !dir)
                    .map(|(p, _)| p)
                    .collect(),
                None => Vec::new(),
            }
        };
        let marked_any = !self.panels[idx].st().model.marked_names().is_empty();
        let pair = if marked_any {
            match marked.as_slice() {
                [a, b] => Some((a.clone(), b.clone())),
                // One marked, and the cursor on another file of the same folder.
                [a] => self
                    .cursor_entry(idx)
                    .filter(|(p, dir, _)| !dir && p != a)
                    .map(|(p, _, _)| (a.clone(), p)),
                _ => None,
            }
        } else {
            let mine = self
                .cursor_entry(idx)
                .filter(|(_, dir, _)| !dir)
                .map(|(p, _, n)| (p, n));
            let other = 1 - idx;
            let theirs = mine.as_ref().and_then(|(_, name)| {
                if !on_disk(other) {
                    return None;
                }
                if let Some((p, false, _)) = self.cursor_entry(other) {
                    return Some(p);
                }
                // The cursor there is on ".." or a folder: the file with the same name.
                let st = self.panels[other].st();
                let base = st.model.path()?;
                st.model
                    .entries()
                    .iter()
                    .find(|e| !e.is_dir() && sort::cmp_ignore_case(&e.name, name).is_eq())
                    .map(|e| base.join(&e.name))
            });
            match (mine, theirs) {
                (Some((m, _)), Some(t)) if idx == 0 => Some((m, t)),
                (Some((m, _)), Some(t)) => Some((t, m)),
                _ => None,
            }
        };
        let Some((a, b)) = pair else {
            self.set_error(idx, hint.into());
            return;
        };
        let result = {
            let theme = self.theme.borrow();
            filecompare::open(self.hwnd(), &a, &b, &theme, &self.dark)
        };
        if let Err(msg) = result {
            self.set_error(idx, format!("Compare: {msg}"));
        }
    }

    /// F3: view a file; on a folder, calculate its size.
    fn view_cursor(&self, idx: usize) {
        if self.panels[idx].st().archive.is_some() {
            self.open_from_archive(idx, OpenKind::View);
            return;
        }
        if self.remote_place(idx).is_some() {
            self.open_from_server(idx, OpenKind::View);
            return;
        }
        let Some((path, is_dir, name)) = self.cursor_entry(idx) else {
            return;
        };
        if is_dir {
            self.calc_dir_sizes(idx, Some(vec![name]));
            return;
        }
        if let Err(msg) = self.view_file(&path) {
            self.set_error(idx, format!("Cannot view {path}: {msg}"));
        }
    }

    /// F4: open the file in the configured editor.
    fn edit_cursor(&self, idx: usize) {
        if self.panels[idx].st().archive.is_some() {
            self.open_from_archive(idx, OpenKind::Edit);
            return;
        }
        if self.remote_place(idx).is_some() {
            self.open_from_server(idx, OpenKind::Edit);
            return;
        }
        let Some((path, is_dir, _)) = self.cursor_entry(idx) else {
            return;
        };
        if is_dir {
            return;
        }
        self.open_in_editor(&path);
    }

    /// Opens the file at `path` in the configured editor (the built-in one by default).
    fn open_in_editor(&self, path: &WPath) {
        let editor = self.settings.borrow().editor.clone();
        let dir = path.parent().map(|(d, _)| d);
        self.run_editor(editor, path, dir);
    }

    /// F3: the built-in viewer with the colors of the language for a text file; the
    /// memory-mapped viewer (hex, very large files, Markdown rendered) for the rest.
    pub(super) fn view_file(&self, path: &WPath) -> std::result::Result<(), String> {
        let theme = self.theme.borrow();
        let lower = path.to_string().to_ascii_lowercase();
        let markdown = lower.ends_with(".md") || lower.ends_with(".markdown");
        if !markdown {
            match crate::editor::open(self.hwnd(), path, crate::editor::Mode::View, &theme, None) {
                Ok(()) => return Ok(()),
                Err(crate::editor::Refusal::Unsuitable) => {}
                Err(crate::editor::Refusal::Failed(why)) => return Err(why),
            }
        }
        viewer::open(self.hwnd(), path, &theme, &self.dark)
    }

    /// Starts `editor` on `path` with nothing to wait for: the built-in editor, or the
    /// program (which the built-in one also falls back to for what it cannot take).
    pub(super) fn run_editor(&self, editor: String, path: &WPath, dir: Option<WPath>) {
        if sc_core::settings::is_builtin_editor(&editor) {
            let theme = self.theme.borrow();
            match crate::editor::open(self.hwnd(), path, crate::editor::Mode::Edit, &theme, None) {
                Ok(()) => return,
                Err(crate::editor::Refusal::Unsuitable) => {}
                Err(crate::editor::Refusal::Failed(why)) => {
                    drop(theme);
                    self.set_error(self.active.get(), format!("Cannot edit {path}: {why}"));
                    return;
                }
            }
            drop(theme);
            run_program(
                sc_core::settings::FALLBACK_EDITOR.to_string(),
                format!("\"{path}\""),
                dir,
            );
            return;
        }
        run_program(editor, format!("\"{path}\""), dir);
    }

    /// Starts `editor` on the temporary copy `path` of a file of an archive or a server,
    /// and calls `done` when it has ended (the user closed the window, or the program
    /// ended: see `edit_session`).
    pub(super) fn launch_editor(
        &self,
        editor: &str,
        path: &WPath,
        dir: Option<WPath>,
        done: impl FnOnce(Exit) + Send + 'static,
    ) {
        if !sc_core::settings::is_builtin_editor(editor) {
            edit_session::launch(editor.to_string(), path, dir, done);
            return;
        }
        // Handed to the window; taken back if the window is refused.
        let done = std::rc::Rc::new(RefCell::new(Some(done)));
        let theirs = done.clone();
        let on_close: Box<dyn FnOnce()> = Box::new(move || {
            if let Some(done) = theirs.borrow_mut().take() {
                done(Exit::Later);
            }
        });
        let opened = {
            let theme = self.theme.borrow();
            crate::editor::open(
                self.hwnd(),
                path,
                crate::editor::Mode::Edit,
                &theme,
                Some(on_close),
            )
        };
        if opened.is_err() {
            let fallback = sc_core::settings::FALLBACK_EDITOR.to_string();
            if let Some(done) = done.borrow_mut().take() {
                edit_session::launch(fallback, path, dir, done);
            }
        }
    }

    /// Shift+F4: asks for a file name and opens that file of the panel's folder in the
    /// editor, made first (empty) if it is not there.
    fn new_file(&self, idx: usize) {
        if self.refuse_in_network(idx) || self.refuse_on_server(idx) {
            return;
        }
        if self.panels[idx].st().archive.is_some() {
            self.set_error(idx, "New file: not inside an archive".into());
            return;
        }
        let Some(base) = self.panels[idx].st().model.path().cloned() else {
            return;
        };
        // The file under the cursor, as TC offers it: typing replaces it.
        let initial = match self.cursor_entry(idx) {
            Some((_, false, name)) => String::from_utf16_lossy(&name),
            _ => String::new(),
        };
        let select = Some((0, initial.encode_utf16().count()));
        let Some(name) = self.ask("New file", "File name:", &initial, select) else {
            return;
        };
        if let Some(problem) = new_file_name_problem(&name) {
            self.set_error(idx, format!("New file: {problem}"));
            return;
        }
        let name_w: Vec<u16> = name.encode_utf16().collect();
        let path = base.join(&name_w);
        let existing = {
            let st = self.panels[idx].st();
            st.model
                .row_of_name(&name_w)
                .and_then(|r| match st.model.row(r) {
                    Some(Row::Entry(_, e)) => Some((r, e.is_dir())),
                    _ => None,
                })
        };
        match existing {
            Some((_, true)) => {
                self.set_error(idx, format!("New file: {name} is a folder"));
            }
            Some((row, false)) => {
                listview::set_cursor(self.panels[idx].list(), row);
                self.open_in_editor(&path);
            }
            None => {
                let op = FileOp::NewFile {
                    parent: base.as_wide().to_vec(),
                    name: name_w.clone(),
                };
                self.run_op_then_edit(idx, op, Some(name_w), false, Some(path));
            }
        }
    }

    /// Applies the quick filter. `None` clears it and leaves filter mode; `Some` (even
    /// empty) enters filter mode with that text.
    fn set_filter(&self, idx: usize, text: Option<String>) {
        let panel = &self.panels[idx];
        let list = panel.list();
        let cursor = listview::cursor(list);
        let count = {
            let mut st = panel.st_mut();
            let keep = st.name_at(cursor);
            st.filter_mode = text.is_some();
            st.model.set_filter(text.as_deref().unwrap_or(""));
            let count = st.model.row_count();
            st.focus_after_load = keep;
            count
        };
        listview::set_count(list, count, false);
        if !self.focus_pending_name(idx) && count > 0 {
            listview::set_cursor(list, cursor.unwrap_or(0).min(count - 1));
        }
        panel.st_mut().focus_after_load = None;
        self.invalidate_chrome(idx);
    }

    /// WM_CHAR in a list: in filter mode, printable characters extend the filter.
    fn filter_char(&self, idx: usize, ch: u16) -> bool {
        if idx >= PANELS {
            return false;
        }
        let active = self.panels[idx].try_st().is_some_and(|st| st.filter_mode);
        if !active || ch <= 0x20 || ch == 0x7F || key_down(VK_CONTROL) {
            return false;
        }
        let mut text = self.panels[idx].st().model.filter_text().to_string();
        text.push_str(&String::from_utf16_lossy(&[ch]));
        self.set_filter(idx, Some(text));
        true
    }

    /// Alt+Shift+Enter (all folders in the panel) or F3 on a folder (`names`).
    fn calc_dir_sizes(&self, idx: usize, names: Option<Vec<Vec<u16>>>) {
        if self.refuse_in_network(idx) || self.refuse_on_server(idx) {
            return;
        }
        let panel = &self.panels[idx];
        let request = {
            let mut st = panel.st_mut();
            let Some(base) = st.model.path().cloned() else {
                return;
            };
            if st.pending.is_some() {
                return; // still loading: sizes would be lost when it is shown
            }
            let all = names.is_none();
            let names = names.unwrap_or_else(|| {
                (0..st.model.row_count())
                    .filter_map(|r| match st.model.row(r) {
                        Some(Row::Entry(_, e)) if e.is_dir() => Some(e.name.to_vec()),
                        _ => None,
                    })
                    .collect()
            });
            if names.is_empty() {
                return;
            }
            st.sizing = true;
            st.resort_after_sizes = all;
            SizeRequest {
                tag: idx,
                generation: st.generation,
                base,
                names,
                current: st.current.clone(),
            }
        };
        let hwnd_raw = self.hwnd().0 as isize;
        spawn_sizes(request, self.size_tx.clone(), move || {
            post(hwnd_raw, WM_APP_DIRSIZE, 0, 0);
        });
        self.invalidate_chrome(idx);
    }

    fn on_size_event(&self, ev: SizeEvent) {
        let (idx, generation) = match &ev {
            SizeEvent::Size {
                tag, generation, ..
            }
            | SizeEvent::Done { tag, generation } => (*tag, *generation),
        };
        if idx >= PANELS {
            return;
        }
        let panel = &self.panels[idx];
        if panel.st().generation != generation {
            return; // the tab moved on (navigation or refresh)
        }
        match ev {
            SizeEvent::Size { name, size, .. } => {
                let row = {
                    let mut st = panel.st_mut();
                    let row = st.model.row_of_name(&name);
                    st.model.set_dir_size(name.into_boxed_slice(), size.bytes);
                    row
                };
                if let Some(row) = row {
                    listview::redraw_row(panel.list(), row);
                }
            }
            SizeEvent::Done { .. } => {
                let list = panel.list();
                let cursor = listview::cursor(list);
                let moved_to = {
                    let mut st = panel.st_mut();
                    st.sizing = false;
                    let resort = std::mem::take(&mut st.resort_after_sizes)
                        && st.model.sort().key == SortKey::Size;
                    resort.then(|| {
                        let entry = cursor.and_then(|r| st.model.entry_index(r));
                        st.model.resort_now();
                        entry.and_then(|e| st.model.row_of_entry(e))
                    })
                };
                if let Some(row) = moved_to {
                    listview::invalidate(list);
                    if let Some(row) = row {
                        listview::set_cursor(list, row);
                    }
                }
                self.invalidate_chrome(idx);
            }
        }
    }

    /// Help > Keyboard Shortcuts: the table of hotkeys.
    fn show_hotkeys(&self) {
        let colors = self.dialog_colors();
        // No borrow is held: the dialog's modal loop re-enters our window procedure.
        let rows = {
            let own = self.settings.borrow().hotkeys.clone();
            commands::help_rows(&self.keymap.borrow(), &own)
        };
        crate::hotkeys_dialog::show(self.hwnd(), &self.dark, colors, rows);
    }

    fn show_about(&self) {
        let text = wide(&format!(
            "Rust Commander {}\r\n\r\n{}",
            env!("CARGO_PKG_VERSION"),
            self.diagnostics()
        ));
        // SAFETY: valid owner HWND and NUL-terminated strings. The message box runs a
        // modal loop that re-enters wndproc; no borrow is held here.
        unsafe {
            crate::util::message_box(
                Some(self.hwnd()),
                PCWSTR(text.as_ptr()),
                w!("About Rust Commander"),
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }

    // ----- tabs ----------------------------------------------------------------------

    // ----- search ---------------------------------------------------------------------

    /// Alt+F7: search window, prefilled with the active panel's folder.
    fn open_search(&self, idx: usize) {
        if self.refuse_on_server(idx) {
            return;
        }
        let Some(path) = self.panels[idx].st().model.path().cloned() else {
            return;
        };
        // Shared borrow of the theme only: re-entrant theme changes retry later
        // (see set_theme).
        let theme = self.theme.borrow();
        search::open(self.hwnd(), &path, &theme, &self.dark);
    }

    /// "Go to file" from the search window: show the file's folder in the active panel
    /// with the cursor on it.
    fn goto_file(&self, path: WPath) {
        let Some((dir, name)) = path.parent() else {
            return;
        };
        let idx = self.active.get();
        let already = self.panels[idx].st().model.path() == Some(&dir)
            && self.panels[idx].st().feed.is_none();
        if already {
            let row = self.panels[idx].st().model.row_of_name(&name);
            if let Some(row) = row {
                listview::set_cursor(self.panels[idx].list(), row);
            }
        } else {
            self.navigate(
                idx,
                dir,
                NavOpts {
                    focus: Some(name),
                    ..NavOpts::default()
                },
            );
        }
        self.bring_to_front(idx);
    }

    fn bring_to_front(&self, idx: usize) {
        // SAFETY: valid HWNDs.
        unsafe {
            let _ = SetForegroundWindow(self.hwnd());
            let _ = SetFocus(Some(self.focus_hwnd(idx)));
        }
        self.activate(idx);
    }

    /// "Feed to panel": the results become a new tab in the active panel.
    fn show_feed(&self, feed: Feed) {
        let idx = self.active.get();
        let panel = &self.panels[idx];
        let sort = panel.st().model.sort();
        let at = panel.active_tab.get() + 1;
        let mut tab = TabState::new();
        tab.model = PanelModel::new(sort);
        tab.model
            .set_hide_attrs(self.settings.borrow().hide_attrs());
        tab.model.reset(feed.root, feed.entries);
        tab.feed = Some(feed.title);
        let title = tab.title();
        panel.tabs.borrow_mut().insert(at, tab);
        tabs::insert(panel.tab_strip.get(), at, &title);
        self.park_active_tab(idx);
        panel.active_tab.set(at);
        self.show_active_tab(idx);
        self.bring_to_front(idx);
    }

    /// Refresh of a search feed: drop entries that no longer exist and update the rest
    /// (after a delete, move or rename). Very large feeds are left as they are. The files
    /// are checked on a worker thread: thousands of attribute reads (on a share, slow
    /// ones) must not freeze the window. The result comes back as `WM_APP_FEED_RESTAT`
    /// (`on_feed_restat`).
    fn refresh_feed(&self, idx: usize, focus: Option<Vec<u16>>) {
        const MAX_RESTAT: usize = 20_000;
        let (base, names) = {
            let st = self.panels[idx].st();
            let Some(base) = st.model.path().cloned() else {
                return;
            };
            if st.model.entries().len() > MAX_RESTAT {
                return;
            }
            let names: Vec<Box<[u16]>> =
                st.model.entries().iter().map(|e| e.name.clone()).collect();
            (base, names)
        };
        let token = self.restat_token[idx].get() + 1;
        self.restat_token[idx].set(token);
        let tx = self.restat_tx.clone();
        let hwnd_raw = self.hwnd().0 as isize;
        let _ = std::thread::Builder::new()
            .name("sc-feed-restat".into())
            .spawn(move || {
                let mut entries: Vec<Entry> =
                    names.iter().filter_map(|n| stat_entry(&base, n)).collect();
                // A renamed file shows up under its new name if the caller told us about it.
                if let Some(f) = &focus
                    && !entries.iter().any(|e| *e.name == **f)
                    && let Some(e) = stat_entry(&base, f)
                {
                    entries.push(e);
                }
                let _ = tx.send(Restat {
                    panel: idx,
                    token,
                    base,
                    entries,
                    focus,
                });
                post(hwnd_raw, WM_APP_FEED_RESTAT, 0, 0);
            });
    }

    /// The checked files of a search results tab: shown if the tab still shows those
    /// results and no newer check was started. Marks and the cursor's name are taken from
    /// the panel as it is now (see `restore_after`).
    fn on_feed_restat(&self, r: Restat) {
        let Restat {
            panel: idx,
            token,
            base,
            entries,
            focus,
        } = r;
        if token != self.restat_token[idx].get() {
            return;
        }
        let panel = &self.panels[idx];
        let list = panel.list();
        let cursor = listview::cursor(list);
        let count = {
            let mut st = panel.st_mut();
            if st.feed.is_none() || st.model.path() != Some(&base) {
                return;
            }
            let (name, marks) = (st.name_at(cursor), st.model.marked_names());
            st.model.reset(base, entries);
            st.model.mark_names(&marks);
            let count = st.model.row_count();
            drop(st);
            (count, name)
        };
        let (count, name) = count;
        listview::set_count(list, count, true);
        let target = focus.or(name);
        let row = target
            .and_then(|n| panel.st().model.row_of_name(&n))
            .or(cursor.map(|c| c.min(count.saturating_sub(1))));
        if let Some(row) = row.filter(|_| count > 0) {
            listview::set_cursor(list, row);
        }
        self.invalidate_chrome(idx);
    }

    fn update_tab_title(&self, idx: usize, tab: usize) {
        let strip = self.panels[idx].tab_strip.get();
        if strip.is_invalid() {
            return;
        }
        let title = {
            let tabs = self.panels[idx].tabs.borrow();
            tabs.get(tab).map(TabState::strip_title)
        };
        if let Some(title) = title {
            tabs::set_text(strip, tab, &title);
            invalidate(strip);
        }
    }

    /// Puts the background state of the active tab aside before another tab is shown.
    fn park_active_tab(&self, idx: usize) {
        let panel = &self.panels[idx];
        let list = panel.list();
        let cursor = listview::cursor(list);
        let top = listview::top_index(list);
        let mut st = panel.st_mut();
        st.saved_cursor = st.name_at(cursor);
        st.saved_row = cursor;
        st.saved_top = top;
        // A load in progress cannot update a hidden list: cancel it and redo it when the
        // tab comes back. A navigation that has not shown anything yet is kept as lazy.
        if let Some(p) = st.pending.take() {
            st.current.store(u64::MAX, Ordering::Release);
            st.loading = false;
            if !p.opts.quiet && st.model.path() != Some(&p.path) {
                st.lazy = Some((p.path, p.opts));
            } else {
                st.needs_refresh = true;
            }
        } else if st.loading {
            // Streaming load whose first batch is already shown: the list is partial.
            st.current.store(u64::MAX, Ordering::Release);
            st.loading = false;
            st.needs_refresh = true;
        }
        // Behind another tab nobody sees it: a folder that is polled is not, until the
        // tab is shown again (what changed meanwhile is then reported at once).
        if let Some(w) = &st.watcher {
            w.set_pace(Pace::Parked);
        }
    }

    /// Shows the active tab's state in the list (no disk access unless the tab was never
    /// loaded or changed in background).
    fn show_active_tab(&self, idx: usize) {
        let panel = &self.panels[idx];
        let list = panel.list();
        let strip = panel.tab_strip.get();
        let tab = panel.active_tab.get();
        tabs::set_current(strip, tab);
        invalidate(strip);
        self.show_tab_window(idx);
        if let Some(w) = &panel.st().watcher {
            w.set_pace(self.watch_pace());
        }
        if self.console_hwnd(idx).is_some() {
            listview::set_count(list, 0, false);
            self.invalidate_chrome(idx);
            if self.compare.borrow().is_some() {
                self.recompare();
            }
            return;
        }
        let (count, row, top, sort, lazy, refresh) = {
            let mut st = panel.st_mut();
            let row = st
                .saved_cursor
                .as_ref()
                .and_then(|n| st.model.row_of_name(n))
                .or(st.saved_row);
            (
                st.model.row_count(),
                row,
                st.saved_top,
                st.model.sort(),
                st.lazy.take(),
                std::mem::take(&mut st.needs_refresh),
            )
        };
        listview::set_sort_arrow(list, sort.key.column(), sort.descending);
        listview::set_count(list, count, false);
        if count > 0 {
            listview::set_cursor(list, row.unwrap_or(0).min(count - 1));
            listview::scroll_to_top(list, top);
        }
        self.invalidate_chrome(idx);
        if let Some((path, opts)) = lazy {
            if path.is_remote() && self.remote.restoring.get() {
                panel.st_mut().lazy = Some((path, opts));
                self.set_error(idx, "Not connected. Ctrl+R connects".into());
            } else {
                self.navigate(idx, path, opts);
            }
        } else if refresh {
            self.refresh(idx);
        }
        // The other tab shows another folder (or the same one again): compare follows.
        if self.compare.borrow().is_some() {
            self.recompare();
        }
    }

    fn switch_tab(&self, idx: usize, tab: usize) {
        let panel = &self.panels[idx];
        if tab == panel.active_tab.get() || tab >= panel.tab_count() {
            return;
        }
        self.park_active_tab(idx);
        panel.active_tab.set(tab);
        self.show_active_tab(idx);
        self.refocus(idx);
    }

    /// Ctrl+T: new tab with the current folder, right after the active one.
    fn new_tab(&self, idx: usize) {
        self.new_tab_at(idx, self.folder_or_home(idx));
    }

    /// The folder panel `idx` shows; the user's, for a console that is about none (opened
    /// on a server's panel).
    fn folder_or_home(&self, idx: usize) -> WPath {
        let shown = self.panels[idx].st().shown_path().cloned();
        shown
            .or_else(|| {
                std::env::var("USERPROFILE")
                    .ok()
                    .and_then(|p| WPath::parse(&p))
            })
            .unwrap_or_else(|| WPath::parse(r"C:\").expect("valid literal path"))
    }

    /// A new tab showing `path`.
    fn new_tab_at(&self, idx: usize, path: WPath) {
        let panel = &self.panels[idx];
        let sort = panel.st().model.sort();
        let at = panel.active_tab.get() + 1;
        let mut tab = TabState::new();
        tab.model = PanelModel::new(sort);
        tab.lazy = Some((path, NavOpts::default()));
        let title = tab.title();
        panel.tabs.borrow_mut().insert(at, tab);
        tabs::insert(panel.tab_strip.get(), at, &title);
        self.park_active_tab(idx);
        panel.active_tab.set(at);
        self.show_active_tab(idx);
        self.refocus(idx);
    }

    /// Ctrl+W / middle click / the × of a console / Ctrl+Shift+W there: closes a tab (the last one stays).
    fn close_tab(&self, idx: usize, tab: usize) {
        let panel = &self.panels[idx];
        if tab >= panel.tab_count() || !self.ask_close_console(idx, tab) {
            return;
        }
        let console = panel.tabs.borrow()[tab].terminal.is_some();
        if console && panel.tab_count() == 1 {
            self.new_tab(idx); // files again in place of the last console
        }
        let count = panel.tab_count();
        if count <= 1 {
            return;
        }
        panel.close_hot.set(None);
        let active = panel.active_tab.get();
        // The active index is right for the list without `tab` before the tab goes: the
        // tab control notifies while it deletes, and the handler reads the active tab.
        if tab == active {
            panel.active_tab.set(tab.min(count - 2));
            // Dropping the state stops its watcher and any listing (generation check).
            let gone = panel.tabs.borrow_mut().remove(tab);
            drop(gone);
            tabs::delete(panel.tab_strip.get(), tab);
            self.show_active_tab(idx);
            self.refocus(idx);
        } else {
            if tab < active {
                panel.active_tab.set(active - 1);
            }
            let gone = panel.tabs.borrow_mut().remove(tab);
            drop(gone);
            tabs::delete(panel.tab_strip.get(), tab);
            tabs::set_current(panel.tab_strip.get(), panel.active_tab.get());
            invalidate(panel.tab_strip.get());
        }
        self.prune_passwords();
    }

    fn cycle_tab(&self, idx: usize, back: bool) {
        let panel = &self.panels[idx];
        let n = panel.tab_count();
        if n > 1 {
            let cur = panel.active_tab.get();
            let next = if back {
                (cur + n - 1) % n
            } else {
                (cur + 1) % n
            };
            self.switch_tab(idx, next);
        }
    }

    /// Alt+Left / Alt+Right.
    fn history_step(&self, idx: usize, forward: bool) {
        let target = {
            let st = self.panels[idx].st();
            let pos = if forward {
                st.hist_pos + 1
            } else {
                match st.hist_pos.checked_sub(1) {
                    Some(p) => p,
                    None => return,
                }
            };
            st.history
                .get(pos)
                .map(|(p, f)| (pos, p.clone(), f.clone()))
        };
        if let Some((pos, path, focus)) = target {
            self.navigate(
                idx,
                path,
                NavOpts {
                    focus,
                    history_index: Some(pos),
                    ..NavOpts::default()
                },
            );
        }
    }

    /// Builds the tabs of both panels from the saved session (only the active tab of
    /// each panel is listed now; the others load when first shown).
    fn restore_tabs(&self) {
        let fallback = WPath::parse(r"C:\").expect("valid literal path");
        let home = std::env::var("USERPROFILE")
            .ok()
            .and_then(|p| WPath::parse(&p))
            .unwrap_or_else(|| fallback.clone());
        let sessions = {
            let s = self.settings.borrow();
            let legacy = |p: &str, default: &WPath| PanelSession {
                tabs: vec![TabSession {
                    path: WPath::parse(p)
                        .unwrap_or_else(|| default.clone())
                        .to_string(),
                    ..TabSession::default()
                }],
                active: 0,
            };
            let pick = |saved: &PanelSession, p: &str, default: &WPath| {
                if saved.tabs.is_empty() {
                    legacy(p, default)
                } else {
                    saved.clone()
                }
            };
            [
                pick(&s.left_tabs, &s.left_path, &fallback),
                pick(&s.right_tabs, &s.right_path, &home),
            ]
        };
        for (idx, session) in sessions.into_iter().enumerate() {
            let panel = &self.panels[idx];
            let mut states = Vec::new();
            for t in &session.tabs {
                let Some(path) = WPath::parse(&t.path) else {
                    continue;
                };
                if let Some(archive) = t.archive.as_ref().and_then(|(a, _)| WPath::parse(a)) {
                    self.pinned_archives.borrow_mut().push(archive.clone());
                    self.remember_archive(&archive);
                }
                let mut tab = TabState::new();
                tab.model = PanelModel::new(t.sort);
                let opts = restored_nav_opts(t);
                tab.saved_cursor = opts.focus.clone();
                tab.lazy = Some((path, opts));
                states.push(tab);
            }
            if states.is_empty() {
                let mut tab = TabState::new();
                tab.lazy = Some((fallback.clone(), NavOpts::default()));
                states.push(tab);
            }
            let active = session.active.min(states.len() - 1);
            let titles: Vec<String> = states.iter().map(|t| t.title()).collect();
            *panel.tabs.borrow_mut() = states;
            panel.active_tab.set(active);
            let strip = panel.tab_strip.get();
            for (i, title) in titles.iter().enumerate() {
                tabs::insert(strip, i, title);
            }
            self.remote.restoring.set(true);
            self.show_active_tab(idx);
            self.remote.restoring.set(false);
        }
    }

    fn panel_session(&self, idx: usize) -> PanelSession {
        let panel = &self.panels[idx];
        let list = panel.list();
        let active = panel.active_tab.get();
        let cursor = listview::cursor(list);
        let top = listview::top_index(list);
        let tabs = panel.tabs.borrow();
        // Consoles are not opened again at the next start.
        let saved_active = tabs[..active]
            .iter()
            .filter(|t| t.terminal.is_none())
            .count();
        let sessions: Vec<TabSession> = tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| t.terminal.is_none())
            .filter_map(|(i, t)| {
                let path = t.shown_path()?.to_string();
                let (top, name) = if i == active {
                    (top, t.name_at(cursor))
                } else if t.model.path().is_some() {
                    (t.saved_top, t.saved_cursor.clone())
                } else {
                    // Never shown since restore: keep what was restored.
                    let opts = t.lazy.as_ref().map(|(_, o)| o);
                    (
                        opts.and_then(|o| o.scroll_top).unwrap_or(0),
                        opts.and_then(|o| o.focus.clone()),
                    )
                };
                // Inside an archive (shown, or a restored tab not loaded yet): store it
                // explicitly so Ctrl+PgDn archives with any extension come back too.
                let known = self.known_archives.borrow();
                let mut archive = WPath::parse(&path)
                    .and_then(|p| sc_core::archive::split_location(&p, &known, &|_| false))
                    .map(|(a, inner)| (a.to_string(), String::from_utf16_lossy(&inner)));
                let mut path = path;
                let mut cursor = name
                    .map(|n| String::from_utf16_lossy(&n))
                    .unwrap_or_default();
                let mut top = top;
                // Encrypted names never reach the INI: save the archive's folder instead.
                if let (Some(loc), Some(ix)) = (&t.archive, &t.archive_index)
                    && ix.headers_encrypted
                    && let Some(shown) = t.shown_path()
                {
                    let (p, c, keys) = session_path_for(loc, true, shown);
                    path = p.to_string();
                    cursor = c.unwrap_or_default();
                    top = 0;
                    archive = keys;
                }
                Some(TabSession {
                    path,
                    sort: t.model.sort(),
                    top,
                    cursor,
                    archive,
                })
            })
            .collect();
        PanelSession {
            active: saved_active.min(sessions.len().saturating_sub(1)),
            tabs: sessions,
        }
    }

    /// The tab of panel `idx` whose × is at `pt` (client coordinates of the strip).
    fn tab_close_at(&self, idx: usize, pt: POINT) -> Option<usize> {
        let panel = &self.panels[idx];
        let strip = panel.tab_strip.get();
        let tab = tabs::hit_test(strip, pt)?;
        let tabs_ = panel.tabs.try_borrow().ok()?;
        // A × on every tab, but the last one of a files tab cannot be closed.
        let closes = tabs_.get(tab)?.terminal.is_some() || tabs_.len() > 1;
        drop(tabs_);
        let mut client = RECT::default();
        // SAFETY: valid HWND and out pointer.
        unsafe { GetClientRect(strip, &mut client) }.ok()?;
        // As it is painted: down to the bottom of the strip.
        let r = RECT {
            bottom: client.bottom,
            ..tabs::item_rect(strip, tab)?
        };
        let x = tabs::close_rect(r, scale(TAB_CLOSE_SIZE, self.dpi()));
        (closes && contains(&x, pt)).then_some(tab)
    }

    /// The mouse moved over the tab strip of panel `idx`.
    fn hover_tab_close(&self, idx: usize, pt: POINT) {
        let hot = self.tab_close_at(idx, pt);
        self.set_tab_close_hot(idx, hot);
        if hot.is_some() {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.panels[idx].tab_strip.get(),
                dwHoverTime: 0,
            };
            // SAFETY: tme is fully initialized for our window.
            unsafe {
                let _ = TrackMouseEvent(&mut tme);
            }
        }
    }

    fn set_tab_close_hot(&self, idx: usize, hot: Option<usize>) {
        let panel = &self.panels[idx];
        if panel.close_hot.replace(hot) != hot {
            invalidate(panel.tab_strip.get());
        }
    }

    fn paint_tab_strip(&self, idx: usize, hwnd: HWND) {
        let panel = &self.panels[idx];
        let Ok(theme) = self.theme.try_borrow() else {
            return;
        };
        // Each title, and whether its tab has a ×.
        let titles: Vec<(String, bool)> = match panel.tabs.try_borrow() {
            Ok(t) => {
                let several = t.len() > 1;
                t.iter()
                    .map(|t| (t.title(), t.terminal.is_some() || several))
                    .collect()
            }
            Err(_) => return,
        };
        let active = panel.active_tab.get();
        let panel_active = idx == self.active.get();
        let pal = &theme.palette;
        let pad = scale(TEXT_PADDING, theme.dpi);
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: BeginPaint/EndPaint pair on the tab control; all GDI objects created
        // here are selected out and deleted before returning.
        unsafe {
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            // Double buffer: no flicker while switching tabs.
            let mem = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, rc.right.max(1), rc.bottom.max(1));
            let old_bmp = SelectObject(mem, HGDIOBJ(bmp.0));
            FillRect(mem, &rc, theme.brushes.window_bg);
            let old_font = SelectObject(mem, HGDIOBJ(theme.font.0));
            SetBkMode(mem, TRANSPARENT);
            for (i, (title, closes)) in titles.iter().enumerate() {
                let Some(mut r) = tabs::item_rect(hwnd, i) else {
                    continue;
                };
                r.bottom = rc.bottom;
                let selected = i == active;
                let (brush, color) = if selected && panel_active {
                    (theme.brushes.active_bg, pal.active_text)
                } else if selected {
                    (theme.brushes.panel_bg, pal.text)
                } else {
                    (theme.brushes.status_bg, pal.text_dim)
                };
                FillRect(mem, &r, brush);
                let edge = RECT {
                    left: r.right - 1,
                    ..r
                };
                FillRect(mem, &edge, theme.brushes.splitter);
                SetTextColor(mem, color);
                let mut tr = RECT {
                    left: r.left + pad,
                    right: r.right - pad,
                    ..r
                };
                if *closes {
                    let mut x = tabs::close_rect(r, scale(TAB_CLOSE_SIZE, theme.dpi));
                    tr.right = x.left;
                    if panel.close_hot.get() == Some(i) {
                        FillRect(mem, &x, theme.brushes.splitter);
                        SetTextColor(mem, pal.text);
                    }
                    draw_text(
                        mem,
                        "\u{d7}",
                        &mut x,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                    SetTextColor(mem, color);
                }
                draw_text(
                    mem,
                    title,
                    &mut tr,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                );
            }
            let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old_font);
            SelectObject(mem, old_bmp);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            let _ = DeleteDC(mem);
            let _ = EndPaint(hwnd, &ps);
        }
    }

    // ----- file operations -----------------------------------------------------------

    /// Items an operation applies to: the marked entries, or the entry under the cursor.
    /// Returns the folder and the names (never "..").
    fn selection(&self, idx: usize) -> Option<(WPath, Vec<Vec<u16>>)> {
        let panel = &self.panels[idx];
        let cursor = listview::cursor(panel.list());
        let st = panel.st();
        let base = st.model.path()?.clone();
        let mut names: Vec<Vec<u16>> = st
            .model
            .marked_names()
            .into_iter()
            .map(|n| n.to_vec())
            .collect();
        if names.is_empty() {
            names.push(st.name_at(cursor)?);
        }
        names.sort();
        Some((base, names))
    }

    fn dialog_colors(&self) -> DialogColors {
        let t = self.theme.borrow();
        DialogColors {
            dark: t.is_dark,
            bg: t.palette.status_bg,
            text: t.palette.text,
            edit_bg: t.palette.panel_bg,
            sel_bg: t.palette.active_bg,
            sel_text: t.palette.active_text,
        }
    }

    fn ask(
        &self,
        title: &str,
        prompt: &str,
        initial: &str,
        select: Option<(usize, usize)>,
    ) -> Option<String> {
        let colors = self.dialog_colors();
        // No borrow is held: the dialog's modal loop re-enters our window procedure.
        dialog::input(
            self.hwnd(),
            &self.dark,
            colors,
            title,
            prompt,
            initial,
            select,
        )
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    }

    /// The items a question is about: one by name, several by count with the first few
    /// names, so a stray mark shows before it is acted on.
    fn describe(names: &[Vec<u16>]) -> String {
        const SHOWN: usize = 3;
        let quoted = |n: &Vec<u16>| format!("\"{}\"", String::from_utf16_lossy(n));
        match names {
            [one] => quoted(one),
            many => {
                let first: Vec<String> = many.iter().take(SHOWN).map(quoted).collect();
                let more = many.len().saturating_sub(SHOWN);
                let tail = if more > 0 {
                    format!(" and {more} more")
                } else {
                    String::new()
                };
                format!("{} items ({}{tail})", many.len(), first.join(", "))
            }
        }
    }

    /// Files and folders among `names` (entries of panel `idx`), for the F5/F6 prompt.
    fn count_kinds(&self, idx: usize, names: &[Vec<u16>]) -> (usize, usize) {
        let st = self.panels[idx].st();
        let wanted: HashSet<&[u16]> = names.iter().map(Vec::as_slice).collect();
        let folders = st
            .model
            .entries()
            .iter()
            .filter(|e| e.is_dir() && wanted.contains(&*e.name))
            .count();
        (names.len().saturating_sub(folders), folders)
    }

    /// F5 / F6: copy or move to the other panel. The TC-style dialog edits the target (with
    /// history), the file mask and the overwrite mode; a plain name for a single item
    /// copies/renames it within the same folder, a relative path goes under the source folder.
    fn copy_or_move(&self, idx: usize, is_move: bool) {
        if self.exiting.get() {
            return; // exit is waiting for the running jobs to stop
        }
        if self.refuse_in_network(idx) {
            return;
        }
        let Some((base, names)) = self.selection(idx) else {
            return;
        };
        let other = self.panels[1 - idx].st().model.path().cloned();
        let archive = self.panels[idx].st().archive.clone();
        self.copy_or_move_items(
            CopyItems::listed(idx, base, names, archive),
            is_move,
            other.as_ref(),
        );
    }

    /// The F5/F6 dialog for `items` with `default_target` filled in, then the job: shared by
    /// the keys, drops into a panel and pastes. Returns whether the work was started (or
    /// queued): false when the dialog was cancelled or the input refused.
    fn copy_or_move_items(
        &self,
        items: CopyItems,
        is_move: bool,
        default_target: Option<&WPath>,
    ) -> bool {
        if self.exiting.get() {
            return false; // exit is waiting for the running jobs to stop
        }
        let CopyItems {
            panel: idx,
            base,
            names,
            sources,
            archive: in_archive,
            listed,
            hold,
        } = items;
        if is_move && in_archive.is_some() && self.writable_panel(idx).is_none() {
            self.set_error(idx, self.not_writable_text(idx));
            return false;
        }
        let other = default_target
            .map(|p| folder_text(&p.to_string()))
            .unwrap_or_default();
        let verb = if is_move { "Move" } else { "Copy" };
        let (files, folders) = if listed {
            self.count_kinds(idx, &names)
        } else {
            let folders = sources.iter().filter(|p| wpath_is_dir(p)).count();
            (sources.len() - folders, folders)
        };
        let single = match names.as_slice() {
            [one] => Some(String::from_utf16_lossy(one)),
            _ => None,
        };
        let prompt = copy_dialog::prompt_text(verb, single.as_deref(), files, folders);
        let history = self.settings.borrow().copy_history.clone();
        let colors = self.dialog_colors();
        // No borrow is held: the dialog's modal loop re-enters our window procedure.
        let Some(choice) = copy_dialog::show(
            self.hwnd(),
            &self.dark,
            colors,
            &copy_dialog::CopyDialogInit {
                title: verb,
                prompt: &prompt,
                target: &other,
                history: &history,
                mask: copy_dialog::DEFAULT_MASK,
                mode: OverwriteMode::default(),
            },
        ) else {
            return false;
        };
        if choice.target.is_empty() {
            return false;
        }
        // F6 to the same name in another case renames in place (TC); for F5 the copy would
        // be the file itself, so resolve_target refuses it below.
        if is_move
            && listed
            && !base.is_remote()
            && let Some(new_name) = copy_dialog::case_only_rename(&choice.target, &names)
        {
            // Inside an archive it is an archive edit; the shell would get a path into it.
            if let Some((loc, ix)) = self.writable_panel(idx) {
                let old = &names[0];
                let old_inner: Vec<u16> = inner_join(&loc, old).encode_utf16().collect();
                let is_dir = ix.get(&old_inner).is_some_and(|e| e.entry.is_dir());
                let new = String::from_utf16_lossy(&new_name);
                self.start_archive_edit(idx, &loc, vec![rename_change(&loc, old, &new, is_dir)]);
                return true;
            }
            let op = FileOp::Rename {
                source: base.join(&names[0]).as_wide().to_vec(),
                new_name: new_name.clone(),
            };
            self.run_op(idx, op, Some(new_name), false);
            return true;
        }
        let typed = names::expand_vars(&choice.target, &|v| std::env::var(v).ok());
        let input = copy_dialog::absolutize(&typed, &base);
        // A folder inside an archive counts as a folder (it is not one on disk).
        let is_dir = |p: &WPath| wpath_is_dir(p) || self.archive_dir_exists(p);
        let resolved = names::resolve_target(&input, &base, &sources, &is_dir)
            .and_then(|t| copy_dialog::exact_target(t, &choice.target, default_target));
        let target = match resolved {
            Ok(t) => t,
            Err(e) => {
                self.set_error(idx, format!("{verb}: {e}"));
                return false;
            }
        };
        // Into an archive (the job refuses RAR), never from another archive.
        let target_dir = target.folder();
        let target_archive = self.archive_location(&target_dir).map(|l| l.archive);
        let connection = match self.copy_connection(&sources, &target_dir) {
            Ok(c) => c,
            Err(e) => {
                self.set_error(idx, format!("{verb}: {e}"));
                return false;
            }
        };
        if connection.is_some() && (in_archive.is_some() || target_archive.is_some()) {
            self.set_error(
                idx,
                "Between an archive and a server: copy to a folder on disk first".into(),
            );
            return false;
        }
        if let (Some(t), Some(s)) = (&target_archive, &in_archive)
            && sc_core::archive::set_key(t) != sc_core::archive::set_key(&s.archive)
        {
            self.set_error(idx, "Copying between archives is not supported yet".into());
            return false;
        }
        // The resolved absolute target goes to the history, not the text as typed.
        self.remember_copy_target(&match &target {
            Target::As(path) => path.to_string(),
            other => folder_text(&other.folder().to_string()),
        });
        // Encrypted names or files in the selection: the password before the job starts.
        if let Some(loc) = &in_archive {
            let needs = self.panels[idx]
                .st()
                .archive_index
                .as_ref()
                .is_some_and(|ix| {
                    ix.headers_encrypted
                        || names.iter().any(|n| {
                            let mut inner = loc.inner.clone();
                            if !inner.is_empty() {
                                inner.push(u16::from(b'\\'));
                            }
                            inner.extend_from_slice(n);
                            ix.subtree(&inner).iter().any(|(_, e)| e.encrypted)
                        })
                });
            if needs
                && self.password_for(&loc.archive).is_none()
                && !self.ask_password(&loc.archive, false)
            {
                return false;
            }
        }
        let password = match (&in_archive, &target_archive) {
            (Some(l), _) => self.password_for(&l.archive),
            // Files added to an encrypted 7z are encrypted; a zip takes them as they are.
            (None, Some(a)) => {
                let needs = |ix: &sc_core::archive::ArchiveIndex| {
                    ix.format == sc_core::archive::Format::SevenZ && ix.encrypted()
                };
                match self.password_for_write(a, &needs) {
                    Some(p) => p,
                    None => return false,
                }
            }
            (None, None) => None,
        };
        // The engine creates a missing target folder on its own thread.
        let spec = JobSpec {
            kind: if is_move { Kind::Move } else { Kind::Copy },
            sources,
            source_archive: in_archive.map(|l| l.archive),
            password,
            target_archive,
            pack: None,
            archive_edit: None,
            remote: connection,
            target,
            mask: MaskSet::parse_names(&choice.mask),
            mode: choice.mode,
        };
        let job = self.start_copy_job(idx, base, spec, choice.queue);
        // Not started: `hold` is dropped here, which tells the source the drop failed.
        if let (Some(id), Some(hold)) = (job, hold)
            && let Some(j) = self.copy_jobs.borrow_mut().get_mut(&id)
        {
            j.hold = Some(hold);
        }
        job.is_some()
    }

    /// Starts a copy/move job (or queues it with `queue`) and opens its progress window.
    /// `idx`/`base` are the source panel and folder: refreshed and unmarked when it is done.
    fn start_copy_job(&self, idx: usize, base: WPath, spec: JobSpec, queue: bool) -> Option<u64> {
        if self.exiting.get() {
            // Exit is waiting for the running jobs: none may start (the F5/F6 dialog may
            // have been open when it began).
            return None;
        }
        let verb = match (&spec.archive_edit, spec.kind) {
            _ if spec.pack.is_some() => "Pack",
            (Some(_), _) => "Update",
            (None, Kind::Copy) => "Copy",
            (None, Kind::Move) => "Move",
        };
        let (dest, new_name) = match &spec.target {
            Target::Into(dir) | Target::Mirror { to: dir, .. } => (dir.clone(), None),
            Target::As(path) => match path.parent() {
                Some((parent, leaf)) => (parent, Some(leaf)),
                None => {
                    self.set_error(idx, format!("{verb}: invalid target path"));
                    return None;
                }
            },
        };
        let from = match (&spec.archive_edit, spec.sources.as_slice()) {
            (Some(e), _) => e.archive.to_string(),
            (None, [one]) => one.to_string(),
            (None, many) => format!("{} items in {base}", many.len()),
        };
        let to = match &spec.target {
            Target::As(path) => path.to_string(),
            other => folder_text(&other.folder().to_string()),
        };
        let kind = spec.kind;
        let hwnd_raw = self.hwnd().0 as isize;
        let wake: Arc<dyn Fn() + Send + Sync> =
            Arc::new(move || post(hwnd_raw, WM_APP_COPY_EVENT, 0, 0));
        let job = if queue {
            self.queue.push(spec, self.job_tx.clone(), wake)
        } else {
            copy::start(spec, self.job_tx.clone(), wake)
        };
        let id = job.id();
        let opened = {
            let theme = self.theme.borrow();
            copy_window::open(self.hwnd(), job.clone(), kind, &theme, &self.dark)
        };
        let hwnd = match opened {
            Ok(h) => h,
            Err(e) => {
                // Nobody could answer its questions: stop it.
                job.cancel();
                self.set_error(idx, format!("{verb}: {}", e.message().trim_end()));
                return None;
            }
        };
        copy_window::set_route(hwnd, &from, &to);
        // Its events are posted, so none is handled before this entry exists.
        self.copy_jobs.borrow_mut().insert(
            id,
            CopyJob {
                hwnd,
                kind,
                panel: idx,
                base,
                dest,
                new_name,
                renamed: Vec::new(),
                hold: None,
            },
        );
        Some(id)
    }

    /// Routes a job event to its progress window; `Finished` also refreshes the panels.
    fn on_copy_event(&self, id: u64, ev: JobEvent) {
        let Some(hwnd) = self.copy_jobs.borrow().get(&id).map(|j| j.hwnd) else {
            return;
        };
        match ev {
            JobEvent::Finished(summary) => {
                let job = self.copy_jobs.borrow_mut().remove(&id);
                copy_window::on_event(hwnd, JobEvent::Finished(summary.clone()));
                if let Some(job) = job {
                    self.on_copy_finished(job, &summary);
                }
                self.on_edit_job_finished(id, summary.state == JobState::Done);
            }
            other => copy_window::on_event(hwnd, other),
        }
    }

    /// Like `on_op_done`: drive info and both panels refreshed, the selection unmarked
    /// when the job completed; items handed to Windows copy go to `IFileOperation` now.
    fn on_copy_finished(&self, job: CopyJob, summary: &Summary) {
        if self.exiting.get() {
            return;
        }
        if let Some(hold) = job.hold {
            hold.finish(summary.state == JobState::Done);
        }
        let idx = job.panel;
        self.request_drive_info(0);
        self.request_drive_info(1);
        if summary.state == JobState::Done && !job.renamed.is_empty() {
            self.on_renamed_in_archive(idx, job.base, &job.renamed);
            return;
        }
        if summary.state == JobState::Done {
            let mut st = self.panels[idx].st_mut();
            if st.model.path() == Some(&job.base) {
                st.model.unmark_all();
            }
        }
        self.refresh(idx);
        self.refresh(1 - idx);
        if summary.windows_copy.is_empty() {
            return;
        }
        // No disk access here: the file operation's own thread creates a missing
        // destination folder (through the shell, which may ask for elevation).
        let sources: Vec<Vec<u16>> = summary
            .windows_copy
            .iter()
            .map(|p| p.as_wide().to_vec())
            .collect();
        // A new name only makes sense for the single item it was given for.
        let new_name = job.new_name.filter(|_| sources.len() == 1);
        let dest = job.dest.as_wide().to_vec();
        let op = match job.kind {
            Kind::Copy => FileOp::Copy {
                sources,
                dest,
                new_name,
            },
            Kind::Move => FileOp::Move {
                sources,
                dest,
                new_name,
            },
        };
        self.run_op(idx, op, None, false);
    }

    /// Exit with copy jobs running: asks, then cancels them all and waits, handling
    /// messages, until every job has finished: one still inside a copy removes its partial
    /// file only once it stops, so the process must not end before. No job can start
    /// meanwhile. Returns whether the window may close.
    fn stop_copy_jobs(&self) -> bool {
        if self.exiting.get() {
            return false; // already waiting
        }
        let n = self.copy_jobs.borrow().len();
        if n == 0 {
            return true;
        }
        let text = if n == 1 {
            "1 operation is running. Stop it and exit?".to_string()
        } else {
            format!("{n} operations are running. Stop them and exit?")
        };
        let text = wide(&text);
        // SAFETY: valid HWND and NUL-terminated strings.
        let answer = unsafe {
            crate::util::message_box(
                Some(self.hwnd()),
                PCWSTR(text.as_ptr()),
                APP_TITLE,
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            )
        };
        if answer != IDYES {
            return false;
        }
        self.exiting.set(true);
        let title = wide("Rust Commander — stopping operations...");
        // SAFETY: valid HWND; NUL-terminated text for the duration of the call.
        unsafe {
            let _ = SetWindowTextW(self.hwnd(), PCWSTR(title.as_ptr()));
        }
        self.cancel_jobs_and_wait(None);
        true
    }

    /// A bug (a panic) was caught on the UI thread: the window's state may be half
    /// updated, so it is not used further. Says so, stops the running copies (they remove
    /// their unfinished files) and closes without saving the settings.
    fn after_panic(&self) {
        let log = crash::log_path().map_or_else(String::new, |p| {
            format!("\n\nDetails were written to {}.", p.display())
        });
        let text = wide(&format!(
            "Rust Commander ran into an internal error and will close. Running copies are \
             stopped and their unfinished files removed.{log}"
        ));
        // SAFETY: valid owner and NUL-terminated strings.
        unsafe {
            crate::util::message_box(
                Some(self.hwnd()),
                PCWSTR(text.as_ptr()),
                APP_TITLE,
                MB_OK | MB_ICONERROR,
            );
        }
        self.exiting.set(true);
        self.cancel_jobs_and_wait(Some(std::time::Duration::from_secs(10)));
        // SAFETY: our own window, destroyed on the thread that created it.
        unsafe {
            let _ = DestroyWindow(self.hwnd());
        }
    }

    /// Asks before running `name`, a program extracted from an archive. `unmarked`: the
    /// archive is marked as downloaded from the internet and the copy could not be.
    fn confirm_run_from_archive(&self, name: &str, unmarked: bool) -> bool {
        let warning = if unmarked {
            "\n\nThe archive came from the internet, and this copy could not be marked so: \
             Windows will not warn about it either."
        } else {
            ""
        };
        let text = wide(&format!(
            "{name} comes from an archive and runs as a program. Run it?{warning}"
        ));
        // SAFETY: valid owner and NUL-terminated strings; no borrow is held.
        let answer = unsafe {
            crate::util::message_box(
                Some(self.hwnd()),
                PCWSTR(text.as_ptr()),
                APP_TITLE,
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            )
        };
        answer == IDYES
    }

    /// Exit while shell operations run (a delete, a rename, a copy handed to Windows):
    /// they end with the process, midway. True when the user wants to exit anyway.
    fn ask_shell_ops(&self) -> bool {
        let n = self.shell_ops.get();
        if n == 0 {
            return true;
        }
        let text = wide(&format!(
            "{n} operation(s) run by Windows (delete, rename, copy) are not finished. \
             Exiting now stops them midway. Exit anyway?"
        ));
        // SAFETY: valid HWND and NUL-terminated strings.
        let answer = unsafe {
            crate::util::message_box(
                Some(self.hwnd()),
                PCWSTR(text.as_ptr()),
                APP_TITLE,
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            )
        };
        answer == IDYES
    }

    /// Cancels every copy job and pumps messages until they are gone (they remove their
    /// unfinished files first), or `limit` has passed.
    fn cancel_jobs_and_wait(&self, limit: Option<std::time::Duration>) {
        let started = std::time::Instant::now();
        let windows: Vec<HWND> = self.copy_jobs.borrow().values().map(|j| j.hwnd).collect();
        for h in windows {
            copy_window::cancel(h);
        }
        let mut quit = None;
        let mut msg = MSG::default();
        // SAFETY: a plain message pump on the UI thread, like the main loop. A WM_QUIT is
        // held until the jobs are done, then put back for the main loop.
        unsafe {
            while !self.copy_jobs.borrow().is_empty() && limit.is_none_or(|l| started.elapsed() < l)
            {
                MsgWaitForMultipleObjects(None, false, 100, QS_ALLINPUT);
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        quit = Some(msg.wParam.0 as i32);
                        continue;
                    }
                    if search::is_dialog_message(&msg) || copy_window::is_dialog_message(&msg) {
                        continue;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                // Also without the wake message (a full queue would lose it).
                let events: Vec<(u64, JobEvent)> = self.job_rx.try_iter().collect();
                for (id, ev) in events {
                    self.on_copy_event(id, ev);
                }
            }
            if let Some(code) = quit {
                PostQuitMessage(code);
            }
        }
    }

    /// Puts an F5/F6 target first in the history and saves it at once (like the command
    /// line history), so it survives a crash.
    fn remember_copy_target(&self, target: &str) {
        push_copy_history(&mut self.settings.borrow_mut().copy_history, target);
        self.save_settings_soon(); // a failure is shown when it is known
    }

    /// Shift+F6, or a slow second click on the cursor row: rename the item under the
    /// cursor in place (TC style). The box covers the name and extension columns and
    /// starts with the name without its extension selected.
    fn rename(&self, idx: usize) {
        if self.refuse_unless_writable(idx) {
            return;
        }
        // Only one box at a time: a box still open elsewhere is accepted first.
        self.end_inline_rename(true, None);
        let panel = &self.panels[idx];
        let list = panel.list();
        let Some(row) = listview::cursor(list) else {
            return;
        };
        let (base, name, stem_len) = {
            let st = panel.st();
            let Some(base) = st.model.path().cloned() else {
                return;
            };
            match st.model.row(row) {
                Some(Row::Entry(_, e)) => (base, e.name.to_vec(), e.stem().len()),
                _ => return,
            }
        };
        // Search feeds use relative names ("sub\\file"): rename only the last part.
        let leaf_start = name
            .iter()
            .rposition(|&c| c == u16::from(b'\\'))
            .map_or(0, |p| p + 1);
        let stem_len = stem_len.saturating_sub(leaf_start);
        let old = String::from_utf16_lossy(&name[leaf_start..]);
        listview::set_cursor(list, row);
        let (Some(name_rc), Some(ext_rc)) = (
            listview::cell_rect(list, row, COL_NAME, true),
            listview::cell_rect(list, row, COL_EXT, false),
        ) else {
            return;
        };
        // A little taller than the row, so the text fits inside the border.
        let pad = scale(2, self.dpi());
        let mut corners = [
            POINT {
                x: name_rc.left,
                y: name_rc.top - pad,
            },
            POINT {
                x: ext_rc.right.max(name_rc.right),
                y: name_rc.bottom + pad,
            },
        ];
        // SAFETY: valid HWNDs and points.
        unsafe {
            for pt in &mut corners {
                let _ = ClientToScreen(list, pt);
                let _ = ScreenToClient(self.hwnd(), pt);
            }
        }
        let rc = RECT {
            left: corners[0].x,
            top: corners[0].y,
            right: corners[1].x,
            bottom: corners[1].y,
        };
        let font = self.theme.borrow().list_font;
        match inline_edit::create(
            self.hwnd(),
            rc,
            &old,
            (0, stem_len),
            font,
            self.hwnd(),
            WM_APP_INLINE_END,
        ) {
            Ok(edit) => {
                *self.inline_rename.borrow_mut() = Some(InlineRename {
                    panel: idx,
                    edit,
                    base,
                    name,
                    leaf_start,
                    old,
                    in_archive: self.writable_panel(idx).is_some(),
                });
            }
            Err(e) => self.set_error(idx, format!("Rename: {}", e.message().trim_end())),
        }
    }

    /// Closes the rename box. `from` is the box that asked (a late request from a box
    /// that is already gone is ignored); None closes whatever box is open.
    fn end_inline_rename(&self, accept: bool, from: Option<HWND>) {
        let r = {
            let Ok(mut slot) = self.inline_rename.try_borrow_mut() else {
                return;
            };
            match &*slot {
                Some(r) if from.is_none_or(|h| h == r.edit) => slot.take(),
                _ => None,
            }
        };
        let Some(r) = r else {
            return;
        };
        let new = inline_edit::text(r.edit);
        // SAFETY: valid HWNDs. Focus goes back to the list before the box is destroyed
        // (its WM_KILLFOCUS then posts a request that finds no box and is ignored).
        unsafe {
            if GetFocus() == r.edit {
                let _ = SetFocus(Some(self.panels[r.panel].list()));
            }
            let _ = DestroyWindow(r.edit);
        }
        let new = new.trim();
        if !accept || new.is_empty() || new == r.old {
            return;
        }
        if let Err(problem) = inline_edit::check_name(new) {
            self.set_error(r.panel, format!("Rename: {problem}"));
            return;
        }
        let shown = self.panels[r.panel].st().model.path().cloned();
        let archive = self.writable_panel(r.panel);
        if !rename_applies(shown.as_ref(), &r.base) || archive.is_some() != r.in_archive {
            self.set_error(
                r.panel,
                "Rename: not done, the panel shows another folder now".to_string(),
            );
            return;
        }
        let new_w: Vec<u16> = new.encode_utf16().collect();
        if let Some((loc, ix)) = archive {
            let old_inner: Vec<u16> = inner_join(&loc, &r.name).encode_utf16().collect();
            let is_dir = ix.get(&old_inner).is_some_and(|e| e.entry.is_dir());
            if archive_rename_clash(&loc, &ix, &r.name, new) {
                self.set_error(r.panel, format!("Rename: {new} already exists"));
                return;
            }
            self.start_archive_edit(
                r.panel,
                &loc,
                vec![rename_change(&loc, &r.name, new, is_dir)],
            );
            return;
        }
        if r.base.is_remote() {
            self.rename_on_server(r.panel, &r.base, &r.name, new);
            return;
        }
        let op = FileOp::Rename {
            source: r.base.join(&r.name).as_wide().to_vec(),
            new_name: new_w.clone(),
        };
        let mut focus = r.name[..r.leaf_start].to_vec();
        focus.extend_from_slice(&new_w);
        self.run_op(r.panel, op, Some(focus), false);
    }

    /// Builds (and discards) the Explorer context menu for a file and a folder of the
    /// active panel on a background thread, so the shell extensions are already loaded
    /// when the user opens the first menu (about half a second saved on that menu).
    fn prewarm_context_menu(&self) {
        let idx = self.active.get();
        let Some(st) = self.panels[idx].try_st() else {
            return;
        };
        let Some(base) = st.model.path().cloned() else {
            return;
        };
        let (mut file, mut dir) = (None, None);
        for r in 0..st.model.row_count() {
            if let Some(Row::Entry(_, e)) = st.model.row(r) {
                let slot = if e.is_dir() { &mut dir } else { &mut file };
                if slot.is_none() {
                    *slot = Some(base.join(&e.name).as_wide().to_vec());
                }
            }
            if file.is_some() && dir.is_some() {
                break;
            }
        }
        drop(st);
        let items: Vec<Vec<u16>> = [file, dir].into_iter().flatten().collect();
        if items.is_empty() {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("sc-menu-prewarm".into())
            .spawn(move || {
                let Ok(_com) = ComApartment::init_sta() else {
                    return;
                };
                for item in items {
                    let _ = contextmenu::prewarm(std::slice::from_ref(&item));
                }
            });
    }

    // ----- TC-style mouse: right button marks, slow click renames ---------------------

    fn on_right_down(&self, idx: usize, pt: POINT) {
        self.disarm_slow_click();
        let list = self.panels[idx].list();
        let row = listview::hit_test(list, pt).map(|(r, _)| r);
        // SAFETY: valid HWND. Activates the panel (NM_SETFOCUS) like any click.
        unsafe {
            let _ = SetFocus(Some(list));
        }
        if let Some(r) = row {
            listview::set_cursor(list, r);
        }
        self.right_press.set(Some(RightPress {
            panel: idx,
            row,
            last: row,
            drag: None,
        }));
        // SAFETY: valid HWND; the capture is released on button up, the timer killed.
        unsafe {
            SetCapture(list);
            SetTimer(Some(list), TIMER_LONG_PRESS, LONG_PRESS_MS, None);
        }
    }

    /// Dragging with the right button held marks (or unmarks) every row passed over:
    /// the first row's mark is inverted and that state is given to all of them.
    fn on_right_drag(&self, idx: usize, pt: POINT) {
        let Some(mut p) = self.right_press.get() else {
            return;
        };
        let (Some(start), Some(last)) = (p.row, p.last) else {
            return;
        };
        let list = self.panels[idx].list();
        let Some(row) = listview::row_for_drag(list, pt.y) else {
            return;
        };
        // Still on the row of the last move: it has its mark and the cursor already.
        if row == last {
            return;
        }
        let value = match p.drag {
            Some(v) => v,
            None => {
                // SAFETY: valid HWND. No long press once a drag started.
                unsafe {
                    let _ = KillTimer(Some(list), TIMER_LONG_PRESS);
                }
                !self.panels[idx].st().model.is_marked(start)
            }
        };
        {
            let mut st = self.panels[idx].st_mut();
            for r in last.min(row)..=last.max(row) {
                st.model.set_mark(r, value);
            }
        }
        // Only the rows passed over and the footer's counts changed: not the whole list and
        // the bars around it, on every mouse move.
        listview::set_cursor(list, row);
        listview::redraw_rows(list, last.min(row), last.max(row));
        self.invalidate_footer(idx);
        p.drag = Some(value);
        p.last = Some(row);
        self.right_press.set(Some(p));
    }

    fn on_right_up(&self, idx: usize) {
        let p = self.right_press.take();
        let list = self.panels[idx].list();
        // SAFETY: valid HWND. right_press is already cleared, so the resulting
        // WM_CAPTURECHANGED does nothing.
        unsafe {
            let _ = KillTimer(Some(list), TIMER_LONG_PRESS);
            let _ = ReleaseCapture();
        }
        // A short press without a drag toggles the mark of the row.
        if let Some(RightPress {
            row: Some(r),
            drag: None,
            ..
        }) = p
        {
            self.toggle_mark(idx, r);
        }
    }

    /// The right button is still down after LONG_PRESS_MS: Explorer context menu for the
    /// marked items (if the row is marked) or the row itself, as on a plain right click.
    fn on_long_press(&self, idx: usize) {
        let list = self.panels[idx].list();
        // SAFETY: valid HWND.
        unsafe {
            let _ = KillTimer(Some(list), TIMER_LONG_PRESS);
        }
        let Some(p) = self.right_press.take() else {
            return;
        };
        if p.drag.is_some() {
            return;
        }
        let mut pt = POINT::default();
        // SAFETY: valid out pointer; right_press is cleared, so WM_CAPTURECHANGED from
        // ReleaseCapture does nothing.
        unsafe {
            let _ = ReleaseCapture();
            if GetCursorPos(&mut pt).is_err() {
                return;
            }
        }
        // The button is still held: open the menu just off the pointer, so releasing it
        // does not pick the item under the pointer (the menu tracks the right button).
        let off = scale(2, self.dpi());
        pt.x += off;
        pt.y += off;
        self.context_menu(idx, pt);
    }

    fn cancel_right_press(&self, idx: usize) {
        if self.right_press.get().is_some_and(|p| p.panel == idx) {
            self.right_press.set(None);
            // SAFETY: valid HWND.
            unsafe {
                let _ = KillTimer(Some(self.panels[idx].list()), TIMER_LONG_PRESS);
            }
        }
    }

    /// A plain left click on the name of the row that already has the cursor, in the
    /// list that already has the focus, may start an in-place rename.
    fn slow_click_candidate(&self, idx: usize, pt: POINT) -> Option<usize> {
        let list = self.panels[idx].list();
        let previous = self.last_click.take();
        let (row, col) = listview::hit_test(list, pt)?;
        let clicked = self.entry_at(idx, row)?;
        let again = previous.as_ref() == Some(&clicked);
        self.last_click.replace(Some(clicked));
        if !again {
            return None;
        }
        // SAFETY: no preconditions.
        if unsafe { GetFocus() } != list
            || key_down(VK_SHIFT)
            || key_down(VK_CONTROL)
            || key_down(VK_MENU)
        {
            return None;
        }
        if (col != COL_NAME && col != COL_EXT) || listview::cursor(list) != Some(row) {
            return None;
        }
        let st = self.panels[idx].try_st()?;
        // In a RAR nothing can be renamed: the click stays a click (no
        // "read-only" message for something the user did not ask for).
        let writable = st.archive.is_none()
            || st
                .archive_index
                .as_ref()
                .is_some_and(|ix| sc_core::archive::write::is_writable(ix.format));
        (writable && matches!(st.model.row(row), Some(Row::Entry(..)))).then_some(row)
    }

    /// Starts the rename after twice the double-click time: a double click still opens, and
    /// there is time to press a key (F3, F4) or go elsewhere instead.
    fn arm_slow_click(&self, idx: usize, row: usize) {
        let list = self.panels[idx].list();
        if listview::cursor(list) != Some(row) {
            return;
        }
        self.slow_click.set(Some((idx, row)));
        // SAFETY: valid HWND; no preconditions.
        unsafe {
            SetTimer(
                Some(list),
                TIMER_SLOW_CLICK,
                GetDoubleClickTime().saturating_mul(2),
                None,
            );
        }
    }

    fn disarm_slow_click(&self) {
        if let Some((idx, _)) = self.slow_click.take() {
            // SAFETY: valid HWND.
            unsafe {
                let _ = KillTimer(Some(self.panels[idx].list()), TIMER_SLOW_CLICK);
            }
        }
    }

    /// The entry in `row` of panel `idx` (None: `..`, or no such row).
    fn entry_at(&self, idx: usize, row: usize) -> Option<ClickedEntry> {
        let st = self.panels[idx].try_st()?;
        Some(ClickedEntry {
            panel: idx,
            folder: st.model.path()?.clone(),
            name: st.name_at(Some(row))?,
        })
    }

    /// Panel `idx` lost the focus or the click was followed by something else: the next one
    /// counts as the first.
    fn forget_click(&self, idx: usize) {
        let here = |c: &ClickedEntry| c.panel == idx;
        if self.last_click.borrow().as_ref().is_some_and(here) {
            self.last_click.replace(None);
        }
        self.disarm_slow_click();
    }

    fn on_slow_click(&self, idx: usize) {
        let list = self.panels[idx].list();
        // SAFETY: valid HWND.
        unsafe {
            let _ = KillTimer(Some(list), TIMER_SLOW_CLICK);
        }
        let Some((panel, row)) = self.slow_click.take() else {
            return;
        };
        // Another folder may show by now: the entry clicked must still be there.
        let same = self.entry_at(idx, row);
        if same.is_none() || *self.last_click.borrow() != same {
            return;
        }
        // SAFETY: no preconditions.
        if panel == idx && listview::cursor(list) == Some(row) && unsafe { GetFocus() } == list {
            self.rename(idx);
        }
    }

    /// F7: new folder in the active panel.
    fn new_folder(&self, idx: usize) {
        if self.refuse_unless_writable(idx) {
            return;
        }
        if self.remote_place(idx).is_some() {
            self.new_folder_on_server(idx);
            return;
        }
        if let Some((loc, ix)) = self.writable_panel(idx) {
            let Some(name) = self.ask("New folder", "Folder name:", "", None) else {
                return;
            };
            let name = name.trim().to_string();
            if let Err(problem) = inline_edit::check_name(&name) {
                self.set_error(idx, format!("New folder: {problem}"));
                return;
            }
            let inner = inner_join(&loc, &name.encode_utf16().collect::<Vec<u16>>());
            if ix
                .get(&inner.encode_utf16().collect::<Vec<u16>>())
                .is_some()
            {
                self.set_error(idx, format!("New folder: \"{name}\" already exists"));
                return;
            }
            self.start_archive_edit(
                idx,
                &loc,
                vec![sc_core::archive::change::Change::AddDir { inner }],
            );
            return;
        }
        let Some(base) = self.panels[idx].st().model.path().cloned() else {
            return;
        };
        let Some(name) = self.ask("New folder", "Folder name:", "", None) else {
            return;
        };
        let name = name.trim();
        if name.contains(['\\', '/']) {
            self.set_error(idx, "New folder: nested paths are not supported yet".into());
            return;
        }
        if let Err(problem) = inline_edit::check_name(name) {
            self.set_error(idx, format!("New folder: {problem}"));
            return;
        }
        let name_w: Vec<u16> = name.encode_utf16().collect();
        let op = FileOp::NewFolder {
            parent: base.as_wide().to_vec(),
            name: name_w.clone(),
        };
        self.run_op(idx, op, Some(name_w), false);
    }

    /// F8 / Del: to the Recycle Bin after our confirmation. Shift: permanently (the
    /// shell asks for confirmation itself).
    fn delete(&self, idx: usize, permanent: bool) {
        if self.refuse_unless_writable(idx) {
            return;
        }
        if self.remote_place(idx).is_some() {
            self.delete_on_server(idx);
            return;
        }
        if let Some((loc, ix)) = self.writable_panel(idx) {
            let Some((_, names)) = self.selection(idx) else {
                return;
            };
            let archive_name = leaf_name(&loc.archive);
            let text = wide(&format!(
                "Delete {} from {archive_name}? It cannot be restored.",
                Self::describe(&names)
            ));
            // SAFETY: valid owner and NUL-terminated strings; no borrow is held.
            let answer = unsafe {
                crate::util::message_box(
                    Some(self.hwnd()),
                    PCWSTR(text.as_ptr()),
                    w!("Delete"),
                    MB_OKCANCEL | MB_ICONWARNING | MB_DEFBUTTON2,
                )
            };
            if answer == IDOK {
                self.start_archive_edit(idx, &loc, archive_changes_for_delete(&loc, &names, &ix));
            }
            return;
        }
        let Some((base, names)) = self.selection(idx) else {
            return;
        };
        if !permanent {
            let text = wide(&format!(
                "Move {} to the Recycle Bin?",
                Self::describe(&names)
            ));
            // SAFETY: valid owner and NUL-terminated strings; modal loop re-enters
            // wndproc, no borrow is held.
            let answer = unsafe {
                crate::util::message_box(
                    Some(self.hwnd()),
                    PCWSTR(text.as_ptr()),
                    w!("Delete"),
                    MB_OKCANCEL | MB_ICONQUESTION | MB_DEFBUTTON1,
                )
            };
            if answer != IDOK {
                return;
            }
        }
        let sources = names
            .iter()
            .map(|n| base.join(n).as_wide().to_vec())
            .collect();
        self.run_op(
            idx,
            FileOp::Delete {
                sources,
                recycle: !permanent,
            },
            None,
            true,
        );
    }

    /// Starts a shell file operation on a worker thread. When it finishes, both panels
    /// are refreshed; `focus` puts the cursor on that name in panel `idx`; `unmark`
    /// clears the marks in panel `idx` after success.
    fn run_op(&self, idx: usize, op: FileOp, focus: Option<Vec<u16>>, unmark: bool) {
        self.run_op_then_edit(idx, op, focus, unmark, None);
    }

    /// `run_op`, then (if it was done) opens `edit` in the editor.
    fn run_op_then_edit(
        &self,
        idx: usize,
        op: FileOp,
        focus: Option<Vec<u16>>,
        unmark: bool,
        edit: Option<WPath>,
    ) {
        // The shell takes plain paths: refuse what it would misread rather than let it act
        // on another item (`report.` read as `report`) or fail as a whole.
        if let Some(problem) = op_paths(&op).find_map(shell_path_problem) {
            self.set_error(idx, format!("Not done: {problem}"));
            return;
        }
        let hwnd_raw = self.hwnd().0 as isize;
        let tx = self.op_tx.clone();
        let base = self.panels[idx].st().model.path().cloned();
        self.shell_ops.set(self.shell_ops.get() + 1);
        fileop::spawn(op, hwnd_raw, move |outcome| {
            let _ = tx.send(OpDone {
                panel: idx,
                focus,
                unmark,
                base,
                outcome,
                edit,
            });
            post(hwnd_raw, WM_APP_FILEOP_DONE, 0, 0);
        });
    }

    fn on_op_done(&self, done: OpDone) {
        self.shell_ops.set(self.shell_ops.get().saturating_sub(1));
        let idx = done.panel;
        // Free space changed (both panels may show the same volume).
        self.request_drive_info(0);
        self.request_drive_info(1);
        let finished = matches!(done.outcome, OpOutcome::Done | OpOutcome::Partial(_));
        if done.unmark && finished {
            let mut st = self.panels[idx].st_mut();
            if st.model.path() == done.base.as_ref() {
                st.model.unmark_all();
            }
        }
        self.refresh_focus(idx, done.focus);
        self.refresh(1 - idx);
        if let (OpOutcome::Done, Some(path)) = (&done.outcome, &done.edit) {
            self.open_in_editor(path);
        }
        match &done.outcome {
            OpOutcome::Failed(hr) => {
                let msg = windows::core::Error::from_hresult(HRESULT(*hr)).message();
                self.set_error(idx, format!("Operation failed: {}", msg.trim_end()));
            }
            OpOutcome::Partial(left_out) => {
                let names: Vec<String> = left_out
                    .iter()
                    .map(|p| {
                        let w = WPath::parse(&String::from_utf16_lossy(p));
                        w.and_then(|w| w.parent().map(|(_, n)| String::from_utf16_lossy(&n)))
                            .unwrap_or_else(|| String::from_utf16_lossy(p))
                    })
                    .collect();
                self.set_error(
                    idx,
                    format!(
                        "Left out, no longer there: {} (the rest was done)",
                        names.join(", ")
                    ),
                );
            }
            OpOutcome::Done | OpOutcome::Aborted => {}
        }
    }

    fn set_error(&self, idx: usize, text: String) {
        self.panels[idx].st_mut().error = Some(text);
        self.invalidate_chrome(idx);
    }

    // ----- context menu --------------------------------------------------------------

    /// Explorer context menu for the marked items (if the row under the cursor is
    /// marked) or for the row under the cursor, at `pt` (screen coordinates).
    fn context_menu(&self, idx: usize, pt: POINT) {
        if self.refuse_in_archive(idx) {
            return;
        }
        let panel = &self.panels[idx];
        let cursor = listview::cursor(panel.list());
        let (mut paths, under_cursor): (Vec<Vec<u16>>, Vec<Vec<u16>>) = {
            let st = panel.st();
            let Some(base) = st.model.path() else {
                return;
            };
            let full = |names: Vec<Vec<u16>>| -> Vec<Vec<u16>> {
                names
                    .iter()
                    .map(|n| base.join(n).as_wide().to_vec())
                    .collect()
            };
            let under_cursor = full(st.name_at(cursor).into_iter().collect());
            let paths = match cursor {
                Some(r) if st.model.is_marked(r) => full(
                    st.model
                        .marked_names()
                        .into_iter()
                        .map(|n| n.to_vec())
                        .collect(),
                ),
                _ => under_cursor.clone(),
            };
            (paths, under_cursor)
        };
        if let Some(problem) = paths.iter().find_map(|p| shell_path_problem(p)) {
            self.set_error(idx, format!("Context menu: {problem}"));
            return;
        }
        // Marked search results can lie in several folders; one menu cannot act on them.
        if !contextmenu::one_folder(&paths) {
            paths = under_cursor;
            self.set_error(
                idx,
                "The marked items are in different folders: \
                 this menu is for the item under the cursor only"
                    .to_string(),
            );
        }
        if paths.is_empty() {
            return;
        }
        let extended = key_down(VK_SHIFT);
        let result = contextmenu::show(self.hwnd(), &paths, pt, extended, &|h| {
            // The old handler is released after the borrow ends: its Release may re-enter.
            let old = self.menu_handler.replace(h);
            drop(old);
        });
        if let Err(e) = result
            && e.code() != HRESULT(0x800704C7_u32 as i32)
        {
            self.set_error(idx, format!("Context menu: {}", e.message().trim_end()));
        }
        // The watcher picks up whatever the command changed.
    }

    fn context_menu_at_cursor(&self, idx: usize) {
        let list = self.panels[idx].list();
        let row = listview::cursor(list).unwrap_or(0);
        let pt = listview::row_screen_point(list, row);
        self.context_menu(idx, pt);
    }

    // ----- mouse ---------------------------------------------------------------------

    fn on_mouse_down(&self, pt: POINT) {
        if self.banner_click(pt) {
            return;
        }
        if let Some(i) = self.button_at(pt) {
            self.pressed_button.set(Some(i));
            // SAFETY: valid HWND. Released in WM_LBUTTONUP; WM_CAPTURECHANGED clears the state.
            unsafe {
                SetCapture(self.hwnd());
            }
            self.invalidate_buttons();
            return;
        }
        if contains(&self.cmd_row.get(), pt) {
            self.focus_cmd_line();
            return;
        }
        if contains(&self.splitter.get(), pt) {
            self.dragging.set(true);
            // SAFETY: valid HWND.
            unsafe {
                SetCapture(self.hwnd());
            }
            return;
        }
        for idx in 0..PANELS {
            let r = self.panels[idx].rects.get();
            if contains(&r.drivebar, pt) || contains(&r.infobar, pt) {
                match self.top_hit(pt) {
                    Some((i, TopHot::Drive(slot))) => self.drive_click(i, slot),
                    Some((i, TopHot::Info(InfoButton::Root))) => {
                        self.activate(i);
                        self.go_root(i);
                    }
                    Some((i, TopHot::Info(InfoButton::Up))) => {
                        self.activate(i);
                        self.go_up(i);
                    }
                    None => self.activate(idx),
                }
                return;
            }
            if contains(&r.pathbar, pt) || contains(&r.footer, pt) {
                self.activate(idx);
                return;
            }
        }
    }

    /// A right click on a drive button: the drive's Explorer context menu (Properties,
    /// Format, Eject, ...), as a right click on a drive in Explorer. False when the click
    /// was not on a drive button.
    fn on_right_click_top(&self, pt: POINT) -> bool {
        let Some((idx, TopHot::Drive(slot))) = self.top_hit(pt) else {
            return false;
        };
        let Some(path) = drive_menu_path(slot) else {
            return true; // the network button has no menu
        };
        let mut screen = pt;
        let extended = key_down(VK_SHIFT);
        // SAFETY: valid HWND; `screen` is a writable POINT.
        unsafe {
            let _ = ClientToScreen(self.hwnd(), &mut screen);
        }
        let result = contextmenu::show(self.hwnd(), &[path], screen, extended, &|h| {
            // The old handler is released after the borrow ends: its Release may re-enter.
            let old = self.menu_handler.replace(h);
            drop(old);
        });
        if let Err(e) = result
            && e.code() != HRESULT(0x800704C7_u32 as i32)
        {
            self.set_error(idx, format!("Context menu: {}", e.message().trim_end()));
        }
        // A label, a format or an eject changes what the info bars show.
        self.request_drive_info(0);
        self.request_drive_info(1);
        true
    }

    // ----- bottom bar ----------------------------------------------------------------

    fn button_at(&self, pt: POINT) -> Option<usize> {
        let row = self.button_row.get();
        if !contains(&row, pt) {
            return None;
        }
        cmdbar::button_rects(row)
            .iter()
            .position(|r| contains(r, pt))
    }

    fn invalidate_top(&self, idx: usize) {
        let r = self.panels[idx].rects.get();
        // SAFETY: valid HWND; client coordinates.
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd()), Some(&r.drivebar), false);
            let _ = InvalidateRect(Some(self.hwnd()), Some(&r.infobar), false);
        }
    }

    fn invalidate_buttons(&self) {
        // SAFETY: valid HWND; client coordinates.
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd()), Some(&self.button_row.get()), false);
        }
    }

    fn on_mouse_up(&self, pt: POINT) {
        let pressed = self.pressed_button.get();
        if pressed.is_none() {
            return;
        }
        // Cleared here too: WM_CAPTURECHANGED does not come if the capture was refused
        // (a background window cannot capture the mouse).
        self.pressed_button.set(None);
        self.invalidate_buttons();
        // SAFETY: releasing our own capture (a no-op if we do not have it).
        unsafe {
            let _ = ReleaseCapture();
        }
        if let Some(i) = pressed
            && self.button_at(pt) == Some(i)
        {
            self.bar_action(BUTTONS[i].1);
        }
    }

    fn on_mouse_hover(&self, pt: POINT) {
        let hot = self.button_at(pt);
        if hot != self.hot_button.get() {
            self.hot_button.set(hot);
            self.invalidate_buttons();
        }
        let top = self.top_hit(pt);
        let old_top = self.hot_top.replace(top);
        if top != old_top {
            for (idx, _) in [old_top, top].into_iter().flatten() {
                self.invalidate_top(idx);
            }
        }
        let on_banner = self.banner_hover(pt);
        if (hot.is_some() || top.is_some() || on_banner) && !self.tracking_leave.get() {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd(),
                dwHoverTime: 0,
            };
            // SAFETY: tme is fully initialized for our window.
            if unsafe { TrackMouseEvent(&mut tme) }.is_ok() {
                self.tracking_leave.set(true);
            }
        }
    }

    /// A button of the bottom row: the same action as its key, in the active panel.
    fn bar_action(&self, action: BarAction) {
        let idx = self.active.get();
        // The action works on the panel, so the panel gets the focus back first.
        self.activate(idx);
        self.run_internal(idx, Internal::Key(action));
    }

    /// Runs a command in panel `idx`, the active one. The focus stays where it is.
    fn run_internal(&self, idx: usize, what: Internal) {
        match what {
            Internal::Menu(cmd) => self.on_menu(cmd),
            Internal::Key(action) => self.run_bar(idx, action),
            Internal::List(cmd) => self.run_list(idx, cmd),
        }
    }

    fn run_list(&self, idx: usize, cmd: ListCmd) {
        match cmd {
            ListCmd::NewFile => self.new_file(idx),
            ListCmd::Rename => self.rename(idx),
            ListCmd::DeletePermanently => self.delete(idx, true),
            ListCmd::ParentFolder => self.go_up(idx),
            ListCmd::RootFolder => self.go_root(idx),
            ListCmd::OpenAsArchive => self.enter_archive_by_content(idx),
            ListCmd::LeftDrives => self.drive_menu(0),
            ListCmd::RightDrives => self.drive_menu(1),
            ListCmd::NextTab => self.cycle_tab(idx, false),
            ListCmd::PrevTab => self.cycle_tab(idx, true),
            ListCmd::QuickFilter => self.toggle_filter(idx),
            ListCmd::FolderSizes => self.calc_dir_sizes(idx, None),
            ListCmd::ContextMenu => self.context_menu_at_cursor(idx),
            ListCmd::NameToCmdLine => self.cmd_insert_cursor(idx, false),
            ListCmd::PathToCmdLine => self.cmd_insert_cursor(idx, true),
            ListCmd::CmdHistory => {
                self.focus_cmd_line();
                cmdbar::show_dropdown(self.combo.get());
            }
        }
    }

    /// Types into the quick filter, or, the second time, stops that and keeps it applied.
    fn toggle_filter(&self, idx: usize) {
        let on = self.panels[idx].st().filter_mode;
        if on {
            self.panels[idx].st_mut().filter_mode = false;
            self.invalidate_chrome(idx);
        } else {
            let text = self.panels[idx].st().model.filter_text().to_string();
            self.set_filter(idx, Some(text));
        }
    }

    fn run_bar(&self, idx: usize, action: BarAction) {
        match action {
            BarAction::View => self.view_cursor(idx),
            BarAction::Edit => self.edit_cursor(idx),
            BarAction::Copy => self.copy_or_move(idx, false),
            BarAction::Move => self.copy_or_move(idx, true),
            BarAction::NewFolder => self.new_folder(idx),
            BarAction::Delete => self.delete(idx, false),
            BarAction::Cmd => self.open_shell(idx, false),
            BarAction::PowerShell => self.open_shell(idx, true),
            BarAction::Exit => {
                // SAFETY: valid HWND. WM_CLOSE saves the settings like Alt+F4.
                unsafe {
                    let _ = PostMessageW(Some(self.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
        }
    }

    fn focus_cmd_line(&self) {
        let combo = self.combo.get();
        if combo.is_invalid() {
            return;
        }
        // SAFETY: valid child HWND.
        unsafe {
            let _ = SetFocus(Some(combo));
        }
    }

    fn cmd_text(&self) -> String {
        let combo = self.combo.get();
        if combo.is_invalid() {
            return String::new();
        }
        cmdbar::text(combo)
    }

    /// Ctrl+Enter: appends the name under the cursor to the command line
    /// (Ctrl+Shift+Enter: the full path).
    fn cmd_insert_cursor(&self, idx: usize, full_path: bool) {
        let Some((path, _, name)) = self.cursor_entry(idx) else {
            return;
        };
        let item = if full_path {
            path.to_string()
        } else {
            String::from_utf16_lossy(&name)
        };
        let mut text = self.cmd_text();
        if !text.is_empty() && !text.ends_with(' ') {
            text.push(' ');
        }
        text.push_str(&command::quote_arg(&item));
        text.push(' ');
        cmdbar::set_text(self.combo.get(), &text);
    }

    /// Keys typed in the command line's edit box. Returns true if handled.
    fn on_cmd_key(&self, vk: VIRTUAL_KEY, alt: bool) -> bool {
        let combo = self.combo.get();
        let idx = self.active.get();
        let ctrl = key_down(VK_CONTROL);
        match vk {
            VK_RETURN if !alt && !ctrl => {
                if cmdbar::is_dropped(combo) {
                    // Picks the highlighted entry into the edit box first.
                    cmdbar::close_dropdown(combo);
                }
                let line = cmdbar::text(combo);
                self.run_command(&line, key_down(VK_SHIFT));
                true
            }
            VK_ESCAPE if !cmdbar::is_dropped(combo) => {
                cmdbar::set_text(combo, "");
                self.activate(idx);
                true
            }
            VK_TAB if !alt && !ctrl => {
                self.activate(idx);
                true
            }
            // F-keys act on the active panel, like in the file list; F10 opens the menu or, with
            // Shift, the menu of the edit box. Alt+F4 is no hotkey: it is left to the system.
            _ if !ctrl && vk != VK_F10 && (VK_F1.0..=VK_F24.0).contains(&vk.0) => {
                let shift = key_down(VK_SHIFT);
                let vk = vk.0;
                self.run_hotkey(
                    idx,
                    Chord {
                        ctrl,
                        alt,
                        shift,
                        vk,
                    },
                )
            }
            _ => false,
        }
    }

    /// Runs one command line: `cd`/drive changes the active panel's folder, anything else
    /// starts in that folder. `keep_open` (Shift+Enter) runs it in a console that stays open.
    fn run_command(&self, line: &str, keep_open: bool) {
        let line = line.trim().to_string();
        if line.is_empty() {
            return;
        }
        let idx = self.active.get();
        let dir = self.folder_or_home(idx);
        let history = {
            let mut s = self.settings.borrow_mut();
            command::push_history(&mut s.cmd_history, &line);
            s.cmd_history.clone()
        };
        // Refills the dropdown (most recent first) and clears the edit box.
        cmdbar::set_items(self.combo.get(), &history);
        match command::parse(&line, &dir) {
            Command::Nothing => {}
            Command::ChangeDir(path) => self.go(idx, path),
            Command::BadDir(target) => {
                self.panels[idx].st_mut().error = Some(format!("cd: not a valid path: {target}"));
                self.invalidate_chrome(idx);
            }
            // A full path to a folder typed alone (`\\server\c$\Windows`, `D:\Work`) opens
            // in the panel, as in TC, instead of in Explorer. Shift+Enter still runs it.
            Command::Run { .. }
                if !keep_open
                    && let Some(path) = command::folder_typed_alone(&line)
                    && (wpath_is_dir(&path) || self.server_of(&path).is_some()) =>
            {
                self.go(idx, path)
            }
            Command::Run { program, args } => {
                // A folder inside an archive is no working folder: the archive's is.
                let home = || {
                    let home = std::env::var("USERPROFILE").ok();
                    home.and_then(|h| WPath::parse(&h))
                };
                let disk = self.panels[idx].st().disk_folder();
                let disk = disk.or_else(home).unwrap_or(dir);
                launch(program, args, line, disk, keep_open)
            }
        }
        // Persist at once so the history survives a crash or a killed process.
        self.save_settings_soon(); // a failure is shown when it is known
    }

    /// A printable character typed in a panel: appended to the command line.
    fn cmd_type_char(&self, ch: u16) {
        let units: Vec<u16> = if (0xD800..0xDC00).contains(&ch) {
            self.pending_surrogate.set(Some(ch));
            return;
        } else if (0xDC00..0xE000).contains(&ch) {
            match self.pending_surrogate.take() {
                Some(high) => vec![high, ch],
                None => return,
            }
        } else {
            vec![ch]
        };
        let mut text = self.cmd_text();
        text.push_str(&String::from_utf16_lossy(&units));
        cmdbar::set_text(self.combo.get(), &text);
    }

    /// Ctrl+Alt+letter: jump to the next name starting with the typed prefix. Keys typed
    /// within a second extend the prefix. Returns false if the key gives no character.
    fn quick_search_key(&self, idx: usize, vk: VIRTUAL_KEY) -> bool {
        let mut state = [0u8; 256];
        let mut buf = [0u16; 4];
        // SAFETY: valid buffers; flag 4 keeps the keyboard state (dead keys) untouched.
        let n = unsafe {
            if GetKeyboardState(&mut state).is_err() {
                return false;
            }
            for k in [
                VK_CONTROL,
                VK_MENU,
                VK_LCONTROL,
                VK_RCONTROL,
                VK_LMENU,
                VK_RMENU,
            ] {
                state[k.0 as usize] = 0;
            }
            ToUnicode(u32::from(vk.0), 0, Some(&state), &mut buf, 4)
        };
        if n <= 0 {
            return false;
        }
        let list = self.panels[idx].list();
        let now = Instant::now();
        let prefix = {
            let mut qs = self.quick_search.borrow_mut();
            let fresh =
                qs.1.is_none_or(|t| now.duration_since(t) > Duration::from_millis(1000));
            if fresh {
                qs.0.clear();
            }
            qs.0.extend_from_slice(&buf[..n as usize]);
            qs.1 = Some(now);
            (qs.0.clone(), fresh)
        };
        let cursor = listview::cursor(list).unwrap_or(0);
        // A fresh single key moves on to the next match; a longer prefix may stay.
        let start = if prefix.1 { cursor + 1 } else { cursor };
        let row = self.panels[idx].st().model.find_prefix(&prefix.0, start);
        if let Some(row) = row {
            listview::set_cursor(list, row);
        }
        // The caller drops the character this key gives (AltGr layouts).
        true
    }

    // ----- menu ----------------------------------------------------------------------

    /// The menu bar is painted dark with the dark theme, also where Windows has no dark
    /// popups to go with it (before Windows 10 1903): a white bar across a dark window
    /// is the worse of the two. It is painted through undocumented messages, so not with
    /// the undocumented dark mode turned off in the settings.
    fn dark_menu_bar(&self) -> bool {
        self.dark.undoc_status() != UndocStatus::DisabledInSettings
            && self.theme.try_borrow().is_ok_and(|t| t.is_dark)
    }

    /// Takes the keys over from the settings: the panels, the menus and the bottom row.
    fn hotkeys_changed(&self) {
        let map = Keymap::new(commands::defaults(), &self.settings.borrow().hotkeys);
        commands::set_editor_keys(&self.settings.borrow().hotkeys);
        // SAFETY: valid HWND.
        let bar = unsafe { GetMenu(self.hwnd()) };
        if !bar.is_invalid() {
            menu::show_keys(bar, &map);
        }
        *self.keymap.borrow_mut() = map;
        self.invalidate_buttons();
    }

    fn update_menu_checks(&self) {
        // SAFETY: valid HWND.
        let bar = unsafe { GetMenu(self.hwnd()) };
        if bar.is_invalid() {
            return;
        }
        let dark = self.theme.try_borrow().is_ok_and(|t| t.is_dark);
        menu::set_checked(bar, Cmd::DarkMode, dark);
        let show_hidden = self.settings.try_borrow().is_ok_and(|s| s.show_hidden);
        menu::set_checked(bar, Cmd::HiddenFiles, show_hidden);
        let show_system = self.settings.try_borrow().is_ok_and(|s| s.show_system);
        menu::set_checked(bar, Cmd::SystemFiles, show_system);
        let show_bar = self.settings.try_borrow().is_ok_and(|s| s.show_button_bar);
        menu::set_checked(bar, Cmd::ButtonBar, show_bar);
        if let Some(st) = self.panels[self.active.get()].try_st() {
            let sort = st.model.sort();
            for (cmd, key) in [
                (Cmd::SortName, SortKey::Name),
                (Cmd::SortExt, SortKey::Ext),
                (Cmd::SortDate, SortKey::Date),
                (Cmd::SortSize, SortKey::Size),
            ] {
                menu::set_checked(bar, cmd, sort.key == key);
            }
            menu::set_checked(
                bar,
                Cmd::SortReverse,
                sort.descending != sort.key.default_descending(),
            );
        }
    }

    /// Menu commands (and the keys that share them). They act on the active panel.
    fn on_menu(&self, cmd: Cmd) {
        let idx = self.active.get();
        match cmd {
            Cmd::Attributes => self.change_attributes(idx),
            Cmd::Properties => self.show_properties(idx),
            Cmd::CalcSpace => {
                let dirs = self.selected_dirs(idx);
                self.calc_dir_sizes(idx, (!dirs.is_empty()).then_some(dirs));
            }
            Cmd::Quit => {
                // SAFETY: valid HWND. WM_CLOSE saves the settings.
                unsafe {
                    let _ = PostMessageW(Some(self.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            Cmd::SelectGroup => self.select_group(idx, true),
            Cmd::UnselectGroup => self.select_group(idx, false),
            Cmd::SelectAll => self.change_marks(idx, |m| m.mark_all(true)),
            Cmd::UnselectAll => self.change_marks(idx, |m| m.unmark_all()),
            Cmd::InvertSelection => self.change_marks(idx, |m| m.invert_marks()),
            Cmd::SelectSameExt => self.select_same_ext(idx),
            Cmd::CutToClipboard => self.copy_to_clipboard(idx, true),
            Cmd::CopyToClipboard => self.copy_to_clipboard(idx, false),
            Cmd::PasteFromClipboard => self.paste_from_clipboard(idx),
            Cmd::CopyNames => self.copy_names(idx, false),
            Cmd::CopyPaths => self.copy_names(idx, true),
            Cmd::Search => self.open_search(idx),
            Cmd::GoBack => self.history_step(idx, false),
            Cmd::GoForward => self.history_step(idx, true),
            Cmd::NewTab => self.new_tab(idx),
            Cmd::CloseTab => self.close_tab(idx, self.panels[idx].active_tab.get()),
            Cmd::CommandPrompt => self.open_shell(idx, false),
            Cmd::Desktop => {
                if let Some(desktop) = desktop_folder() {
                    self.go(idx, desktop);
                }
            }
            Cmd::SwapPanels => {
                let p0 = self.panels[0].st().shown_path().cloned();
                let p1 = self.panels[1].st().shown_path().cloned();
                if let (Some(p0), Some(p1)) = (p0, p1) {
                    self.go(0, p1);
                    self.go(1, p0);
                }
            }
            Cmd::TargetEqualsSource => {
                if let Some(p) = self.panels[idx].st().shown_path().cloned() {
                    self.go(1 - idx, p);
                }
            }
            Cmd::SortName => self.set_sort_column(idx, SortKey::Name.column()),
            Cmd::SortExt => self.set_sort_column(idx, SortKey::Ext.column()),
            Cmd::SortDate => self.set_sort_column(idx, SortKey::Date.column()),
            Cmd::SortSize => self.set_sort_column(idx, SortKey::Size.column()),
            Cmd::SortReverse => {
                let key = self.panels[idx].st().model.sort().key;
                self.set_sort_column(idx, key.column());
            }
            Cmd::HiddenFiles => self.toggle_shown(false),
            Cmd::SystemFiles => self.toggle_shown(true),
            Cmd::Refresh => self.reread(idx),
            Cmd::Options => self.show_settings(),
            Cmd::DarkMode => self.toggle_dark(),
            Cmd::SaveSettings => {
                self.save_settings_soon(); // a failure is shown when it is known
            }
            Cmd::About => self.show_about(),
            Cmd::Hotkeys => self.show_hotkeys(),
            Cmd::CheckUpdates => self.check_for_updates(true),
            Cmd::CompareFolders => self.toggle_compare(idx),
            Cmd::SyncFolders => self.start_sync(idx),
            Cmd::CompareFiles => self.compare_files(idx),
            Cmd::Pack => self.pack(idx),
            Cmd::MultiRename => self.multi_rename(idx),
            Cmd::ButtonBar => self.toggle_bar(),
            Cmd::EditButtonBar => self.edit_bar(bar_dialog::Start::Edit(0)),
            Cmd::ImportButtonBar => self.import_bar(),
        }
    }

    /// F11 / F12: a cmd or PowerShell window in the active tab's folder (on disk).
    fn open_shell(&self, idx: usize, powershell: bool) {
        if let Some(place) = self.remote_place(idx) {
            self.server_console(idx, &place);
            return;
        }
        let dir = self.panels[idx].st().disk_folder();
        if let Some(dir) = dir {
            open_console(dir, powershell);
        }
    }

    /// Names of the selected folders (marked, or the one under the cursor).
    fn selected_dirs(&self, idx: usize) -> Vec<Vec<u16>> {
        let Some((_, names)) = self.selection(idx) else {
            return Vec::new();
        };
        let st = self.panels[idx].st();
        names
            .into_iter()
            .filter(|n| {
                st.model
                    .row_of_name(n)
                    .and_then(|r| match st.model.row(r) {
                        Some(Row::Entry(_, e)) => Some(e.is_dir()),
                        _ => None,
                    })
                    .unwrap_or(false)
            })
            .collect()
    }

    /// Num+ / Num-: (un)mark files matching a mask (`*.txt;*.log | temp*`).
    fn select_group(&self, idx: usize, select: bool) {
        let (title, prompt) = if select {
            (
                "Select Group",
                "Mark files matching (; separates masks, | excludes):",
            )
        } else {
            (
                "Unselect Group",
                "Unmark files matching (; separates masks, | excludes):",
            )
        };
        let Some(text) = self.ask(title, prompt, "*.*", None) else {
            return;
        };
        let masks = MaskSet::parse_names(&text);
        self.change_marks(idx, |m| {
            m.set_marks_where(select, |e| !e.is_dir() && masks.matches(&e.name))
        });
    }

    /// Alt+Num+: marks all files with the extension of the file under the cursor.
    fn select_same_ext(&self, idx: usize) {
        let Some((_, is_dir, name)) = self.cursor_entry(idx) else {
            return;
        };
        if is_dir {
            return;
        }
        let ext: Vec<u16> = match name.iter().rposition(|&c| c == u16::from(b'.')) {
            Some(p) if p > 0 => name[p + 1..].to_vec(),
            _ => Vec::new(),
        };
        self.change_marks(idx, |m| {
            m.set_marks_where(true, |e| {
                let x = e.ext();
                !e.is_dir() && x.len() == ext.len() && starts_with_ignore_case(x, &ext)
            })
        });
    }

    fn copy_names(&self, idx: usize, full_path: bool) {
        let Some((base, names)) = self.selection(idx) else {
            return;
        };
        let lines: Vec<String> = names
            .iter()
            .map(|n| {
                if full_path {
                    base.join(n).to_string()
                } else {
                    String::from_utf16_lossy(n)
                }
            })
            .collect();
        if !crate::util::set_clipboard_text(self.hwnd(), &lines.join("\r\n")) {
            self.set_error(idx, "Clipboard is busy, try again".into());
        }
    }

    /// Alt+Enter: the shell's Properties window for the entry under the cursor (or the
    /// first marked one).
    fn show_properties(&self, idx: usize) {
        if self.refuse_in_archive(idx) {
            return;
        }
        use windows::Win32::UI::Shell::{SHOP_FILEPATH, SHObjectProperties};
        let Some((base, names)) = self.selection(idx) else {
            return;
        };
        let Some(first) = names.first() else {
            return;
        };
        let path = base.join(first).to_shell_display_nul();
        // SAFETY: valid owner and NUL-terminated path; the shell shows the sheet modeless.
        unsafe {
            let _ = SHObjectProperties(
                Some(self.hwnd()),
                SHOP_FILEPATH,
                PCWSTR(path.as_ptr()),
                PCWSTR::null(),
            );
        }
    }

    /// Change Attributes: read-only/hidden/system/archive for the selection. Mixed
    /// states start as "leave unchanged".
    fn change_attributes(&self, idx: usize) {
        if self.refuse_in_archive(idx) {
            return;
        }
        let Some((base, names)) = self.selection(idx) else {
            return;
        };
        let attrs: Vec<u32> = {
            let st = self.panels[idx].st();
            names
                .iter()
                .filter_map(|n| match st.model.row(st.model.row_of_name(n)?) {
                    Some(Row::Entry(_, e)) => Some(e.attrs),
                    _ => None,
                })
                .collect()
        };
        let mut initial = [None; 4];
        for (slot, (_, bit)) in initial.iter_mut().zip(dialog::ATTRS) {
            let on = attrs.iter().filter(|a| *a & bit != 0).count();
            *slot = if on == attrs.len() {
                Some(true)
            } else if on == 0 {
                Some(false)
            } else {
                None
            };
        }
        let info = if names.len() == 1 {
            String::from_utf16_lossy(&names[0])
        } else {
            format!("{} items", names.len())
        };
        let colors = self.dialog_colors();
        let Some(new) = dialog::attributes(self.hwnd(), &self.dark, colors, &info, initial) else {
            return;
        };
        if new == initial {
            return;
        }
        let (mut set, mut clear) = (0u32, 0u32);
        for (v, (_, bit)) in new.iter().zip(dialog::ATTRS) {
            match v {
                Some(true) => set |= bit,
                Some(false) => clear |= bit,
                None => {}
            }
        }
        let paths: Vec<WPath> = names.iter().map(|n| base.join(n)).collect();
        // Off the UI thread: many files or a slow network share must not freeze it.
        // The folder watcher shows the new attributes.
        let _ = std::thread::Builder::new()
            .name("sc-attrs".into())
            .spawn(move || set_attributes(&paths, set, clear));
    }

    /// Show > Hidden Files (Ctrl+H) and Show > System Files.
    fn toggle_shown(&self, system: bool) {
        {
            let mut s = self.settings.borrow_mut();
            let flag = if system {
                &mut s.show_system
            } else {
                &mut s.show_hidden
            };
            *flag = !*flag;
        }
        self.apply_hide_attrs();
        self.save_settings_soon(); // a failure is shown when it is known
    }

    /// Re-filters every tab of both panels by the hidden/system files settings, keeping
    /// the cursor on the same entry where it is still shown.
    fn apply_hide_attrs(&self) {
        let hide = self.settings.borrow().hide_attrs();
        for (idx, panel) in self.panels.iter().enumerate() {
            let list = panel.list();
            let cursor = listview::cursor(list);
            let keep = panel.st().name_at(cursor);
            for tab in panel.tabs.borrow_mut().iter_mut() {
                tab.model.set_hide_attrs(hide);
            }
            let count = panel.st().model.row_count();
            listview::set_count(list, count, false);
            let row = keep.and_then(|n| panel.st().model.row_of_name(&n));
            if let Some(row) = row.or(cursor.map(|c| c.min(count.saturating_sub(1))))
                && count > 0
            {
                listview::set_cursor(list, row);
            }
            listview::invalidate(list);
            self.invalidate_chrome(idx);
        }
    }

    /// Dark <-> Normal: switches between the dark and the light theme explicitly.
    fn toggle_dark(&self) {
        let dark_now = self.theme.borrow().is_dark;
        self.settings.borrow_mut().theme_mode = if dark_now {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        };
        self.refresh_theme(true);
        self.invalidate_chrome(0);
        self.invalidate_chrome(1);
        self.save_settings_soon(); // a failure is shown when it is known
    }

    fn drag_splitter(&self, x: i32) {
        let split_w = scale(SPLITTER_WIDTH, self.dpi());
        let avail = (self.client.get().0 - split_w).max(1);
        self.split_ratio
            .set(((x - split_w / 2) as f64 / avail as f64).clamp(0.0, 1.0));
        self.layout();
    }

    fn cursor_over_splitter(&self) -> bool {
        if self.dragging.get() {
            return true;
        }
        let mut pt = POINT::default();
        // SAFETY: valid out pointer and HWND.
        unsafe {
            if GetCursorPos(&mut pt).is_err() {
                return false;
            }
            let _ = ScreenToClient(self.hwnd(), &mut pt);
        }
        contains(&self.splitter.get(), pt)
    }

    // ----- list view notifications (may run re-entrantly) ----------------------------

    fn panel_of(&self, hwnd: HWND) -> Option<usize> {
        self.panels.iter().position(|p| p.list() == hwnd)
    }

    fn on_notify(&self, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        // SAFETY: for WM_NOTIFY lparam points to an NMHDR (or a larger struct starting
        // with one, as identified by `code`) that is valid for the duration of the call.
        let hdr = unsafe { &*(lparam.0 as *const NMHDR) };
        if hdr.code == TCN_SELCHANGE
            && let Some(idx) = self
                .panels
                .iter()
                .position(|p| p.tab_strip.get() == hdr.hwndFrom)
        {
            if let Some(tab) = tabs::current(hdr.hwndFrom) {
                self.switch_tab(idx, tab);
            }
            self.activate(idx);
            return LRESULT(0);
        }
        let Some(idx) = self.panel_of(hdr.hwndFrom) else {
            // SAFETY: plain forwarding.
            return unsafe { DefWindowProcW(self.hwnd(), WM_NOTIFY, wparam, lparam) };
        };
        match hdr.code {
            LVN_GETDISPINFOW => {
                // SAFETY: code identifies an NMLVDISPINFOW.
                let info = unsafe { &mut *(lparam.0 as *mut NMLVDISPINFOW) };
                self.get_disp_info(idx, &mut info.item);
            }
            NM_CUSTOMDRAW => return self.list_custom_draw(idx, lparam),
            LVN_ODFINDITEMW => {
                // SAFETY: code identifies an NMLVFINDITEMW; psz is a NUL-terminated
                // string owned by the control for the duration of the notification.
                let find = unsafe { &*(lparam.0 as *const NMLVFINDITEMW) };
                // Only a search by text has a string to read (typing in the list).
                use windows::Win32::UI::Controls::{LVFI_PARTIAL, LVFI_STRING};
                if find.lvfi.flags.0 & (LVFI_STRING.0 | LVFI_PARTIAL.0) == 0
                    || find.lvfi.psz.is_null()
                {
                    return LRESULT(-1);
                }
                // SAFETY: as above; the flags say psz is set, and it is not null.
                let prefix = unsafe { find.lvfi.psz.as_wide() };
                let start = find.iStart.max(0) as usize;
                let Some(st) = self.panels[idx].try_st() else {
                    return LRESULT(-1);
                };
                return LRESULT(
                    st.model
                        .find_prefix(prefix, start)
                        .map_or(-1, |r| r as isize),
                );
            }
            LVN_COLUMNCLICK => {
                // SAFETY: code identifies an NMLISTVIEW.
                let nm = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                let mut column = nm.iSubItem.max(0) as usize;
                // The right end of the Name header stands for the hidden Ext column.
                if column == COL_NAME
                    && self.ext_after_name()
                    && listview::ext_zone_clicked(self.panels[idx].list(), self.column_dpi())
                {
                    column = COL_EXT;
                }
                self.set_sort_column(idx, column);
            }
            NM_DBLCLK => {
                // SAFETY: a list view's NM_DBLCLK comes with an NMITEMACTIVATE.
                let item = unsafe { (*(lparam.0 as *const NMITEMACTIVATE)).iItem };
                let cursor = listview::cursor(self.panels[idx].list());
                if double_clicked_row(item, cursor).is_some() {
                    self.open_cursor(idx);
                }
            }
            LVN_BEGINDRAG => {
                // SAFETY: code identifies an NMLISTVIEW.
                let nm = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                if let Ok(row) = usize::try_from(nm.iItem) {
                    self.drag_began.set(true);
                    self.begin_drag(idx, row);
                }
            }
            NM_SETFOCUS => {
                self.active.set(idx);
                self.invalidate_chrome(0);
                self.invalidate_chrome(1);
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn get_disp_info(&self, idx: usize, item: &mut LVITEMW) {
        // Re-entrant path: never panic on a busy borrow, just leave the item empty.
        let Some(st) = self.panels[idx].try_st() else {
            copy_text(item, &[]);
            return;
        };
        let Some(row) = st.model.row(item.iItem.max(0) as usize) else {
            return;
        };
        // Hidden and system entries get a dimmed icon, as in Total Commander (the "!" on
        // it is drawn in `list_custom_draw`).
        if item.mask.contains(LVIF_STATE)
            && item.stateMask.0 & LVIS_CUT.0 != 0
            && matches!(row, Row::Entry(_, e) if e.is_hidden())
        {
            item.state.0 |= LVIS_CUT.0;
        }
        if item.mask.contains(LVIF_IMAGE)
            && let Ok(mut icons) = self.icons.try_borrow_mut()
            && let Some(icons) = icons.as_mut()
        {
            let special_dir = || {
                let dir = st.model.path()?;
                let on = self
                    .settings
                    .try_borrow()
                    .is_ok_and(|s| s.special_folder_icons);
                (on && st.archive.is_none()
                    && st.terminal.is_none()
                    && crate::icons::special_icons_allowed(dir))
                .then_some(dir)
            };
            item.iImage = match row {
                Row::Parent => icons.folder,
                Row::Entry(_, e) if crate::icons::may_be_special(e) => match special_dir() {
                    Some(dir) => {
                        let hwnd_raw = self.hwnd().0 as isize;
                        icons.for_special_folder(dir, &e.name, || {
                            Box::new(move || post(hwnd_raw, WM_APP_FOLDER_ICONS, 0, 0))
                        })
                    }
                    None => icons.folder,
                },
                Row::Entry(_, e) if e.is_dir() => icons.folder,
                Row::Entry(_, e) => icons.for_ext(e.ext()),
            };
        }
        if !item.mask.contains(LVIF_TEXT) {
            return;
        }
        let col = item.iSubItem.max(0) as usize;
        match (row, col) {
            (Row::Parent, COL_NAME) => copy_text(item, &[b'.' as u16, b'.' as u16]),
            (Row::Parent, COL_SIZE) => copy_str(item, "<DIR>"),
            (Row::Parent, _) => copy_text(item, &[]),
            (Row::Entry(_, e), COL_NAME) if self.ext_after_name() => copy_text(item, &e.name),
            (Row::Entry(_, e), COL_NAME) => copy_text(item, e.stem()),
            // Hidden while the name shows it; empty too, should the column be seen.
            (Row::Entry(_, e), COL_EXT) if !self.ext_after_name() => copy_text(item, e.ext()),
            (Row::Entry(_, e), COL_SIZE) if e.is_dir() => match st.model.dir_size(&e.name) {
                Some(size) => copy_text(item, CellText::grouped(size).units()),
                None => copy_str(item, "<DIR>"),
            },
            (Row::Entry(_, e), COL_SIZE) => copy_text(item, CellText::grouped(e.size).units()),
            (Row::Entry(_, e), COL_DATE) => copy_text(item, CellText::filetime(e.mtime).units()),
            // Permissions, as `chmod` takes them.
            (Row::Entry(_, e), COL_ATTR) if st.model.path().is_some_and(WPath::is_remote) => {
                copy_str(item, &format!("{:03o}", e.reparse_tag & 0o7777))
            }
            (Row::Entry(_, e), COL_ATTR) => copy_text(item, CellText::attrs(e.attrs).units()),
            _ => copy_text(item, &[]),
        }
    }

    fn list_custom_draw(&self, idx: usize, lparam: LPARAM) -> LRESULT {
        // SAFETY: NM_CUSTOMDRAW from a list view carries an NMLVCUSTOMDRAW.
        let cd = unsafe { &mut *(lparam.0 as *mut NMLVCUSTOMDRAW) };
        let stage = cd.nmcd.dwDrawStage;
        if stage == CDDS_PREPAINT {
            let after = if self.own_lines() {
                CDRF_NOTIFYPOSTPAINT
            } else {
                0
            };
            return LRESULT((CDRF_NOTIFYITEMDRAW | after) as isize);
        }
        // The lines between the columns, where Windows draws none on a dark list.
        if stage == CDDS_POSTPAINT {
            if self.own_lines()
                && let Ok(theme) = self.theme.try_borrow()
            {
                let list = cd.nmcd.hdr.hwndFrom;
                listview::draw_column_lines(list, cd.nmcd.hdc, theme.brushes.splitter);
            }
            return LRESULT(CDRF_DEFAULT);
        }
        // The "!" of a hidden or system entry, over its icon once the row is painted.
        if stage == CDDS_ITEMPOSTPAINT {
            if let Ok(theme) = self.theme.try_borrow()
                && let Some(icon) = listview::icon_rect(self.panels[idx].list(), cd.nmcd.dwItemSpec)
            {
                let pal = &theme.palette;
                listview::draw_hidden_mark(cd.nmcd.hdc, icon, pal.hidden_mark, pal.list_bg);
            }
            return LRESULT(CDRF_DEFAULT);
        }
        if stage == CDDS_ITEMPREPAINT {
            let row = cd.nmcd.dwItemSpec;
            let list = cd.nmcd.hdr.hwndFrom;
            // The cursor row the app paints itself: its brush and color, and the colors
            // of the "!" if the entry is hidden.
            let mut own_row = None;
            let mut hidden = false;
            if let (Some(st), Ok(theme)) = (self.panels[idx].try_st(), self.theme.try_borrow()) {
                let pal = &theme.palette;
                let cmp = match (&st.cmp, st.model.row(row)) {
                    (Some(map), Some(Row::Entry(_, e))) => {
                        cmp_color(map.get(&e.name).copied(), pal)
                    }
                    _ => None,
                };
                cd.clrText = match st.model.row(row) {
                    _ if st.model.is_marked(row) => pal.marked,
                    _ if cmp.is_some() => cmp.unwrap_or(pal.list_text),
                    Some(Row::Entry(_, e)) if e.is_hidden() => pal.list_dim,
                    _ => pal.list_text,
                };
                cd.clrTextBk = if self.drop_hover.get() == Some((idx, row)) {
                    pal.active_bg
                } else {
                    pal.list_bg
                };
                hidden = matches!(st.model.row(row), Some(Row::Entry(_, e)) if e.is_hidden());
                // Where Windows has no dark list (and the dark mode of Windows 10 has
                // none), its cursor row would be bright blue, or nearly white in the
                // panel without the keyboard: the row is painted here instead, in the
                // colors of the theme.
                if self.own_rows() && listview::is_selected(list, row) {
                    // SAFETY: no preconditions.
                    let focused = unsafe { GetFocus() } == list;
                    let (brush, color) = if focused {
                        (theme.brushes.active_bg, pal.active_bg)
                    } else {
                        (theme.brushes.idle_bg, pal.idle_bg)
                    };
                    if focused && cd.clrText == pal.list_text {
                        cd.clrText = pal.active_text;
                    }
                    own_row = Some((brush, color, pal.hidden_mark));
                }
            }
            // Nothing is borrowed any more: painting the row asks this window for the
            // row's texts and icon.
            if let Some((brush, color, mark)) = own_row {
                listview::draw_selected_row(cd, brush, color);
                if hidden && let Some(icon) = listview::icon_rect(list, row) {
                    listview::draw_hidden_mark(cd.nmcd.hdc, icon, mark, color);
                }
                return LRESULT(CDRF_SKIPDEFAULT as isize);
            }
            if hidden {
                return LRESULT(CDRF_NOTIFYPOSTPAINT as isize);
            }
        }
        LRESULT(CDRF_DEFAULT)
    }

    /// Header text color in dark mode (the DarkMode_ItemsView theme paints the background
    /// dark but leaves black text). Light mode keeps the default drawing.
    ///
    /// While extensions follow the name, the Name item also gets the "Ext" part drawn into
    /// its right end, in both modes (`listview::draw_ext_zone`).
    fn header_custom_draw(&self, lparam: LPARAM) -> Option<LRESULT> {
        let theme = self.theme.try_borrow().ok()?;
        let dark = theme.is_dark && self.dark.undoc_active();
        let ext_zone = self.ext_after_name();
        // SAFETY: NM_CUSTOMDRAW from a header carries an NMCUSTOMDRAW.
        let cd = unsafe { &*(lparam.0 as *const NMCUSTOMDRAW) };
        if theme.is_dark && !dark {
            // No dark header theme to ask for: the whole header is painted here.
            return Some(listview::header_own_draw(cd, &theme, ext_zone));
        }
        if !dark && !ext_zone {
            return None;
        }
        let on_name = ext_zone && cd.dwItemSpec == COL_NAME;
        // The dark list of Windows 11 has its column lines a pixel left of these dividers.
        let align = dark && self.dark.dark_list_rows();
        if cd.dwDrawStage == CDDS_PREPAINT {
            return Some(LRESULT(CDRF_NOTIFYITEMDRAW as isize));
        }
        if cd.dwDrawStage == CDDS_ITEMPREPAINT {
            if dark {
                // SAFETY: hdc is the header's paint DC for this item.
                unsafe {
                    SetTextColor(cd.hdc, theme.palette.text);
                }
            }
            return Some(LRESULT(if on_name || align {
                CDRF_NOTIFYPOSTPAINT as isize
            } else {
                CDRF_DEFAULT
            }));
        }
        if cd.dwDrawStage == CDDS_ITEMPOSTPAINT && (on_name || align) {
            if on_name {
                listview::draw_ext_zone(
                    cd.hdr.hwndFrom,
                    cd.hdc,
                    cd.uItemState,
                    theme.column_dpi,
                    dark.then_some(theme.palette.text),
                );
            }
            if align {
                listview::align_header_divider(cd);
            }
            return Some(LRESULT(CDRF_DEFAULT));
        }
        None
    }

    // ----- painting ------------------------------------------------------------------

    fn paint(&self) {
        let theme = self.theme.borrow();
        let pal = &theme.palette;
        let pad = scale(TEXT_PADDING, theme.dpi);
        let splitter = self.splitter.get();
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: BeginPaint/EndPaint pair on our own window; the previous font is restored
        // before EndPaint; all brushes/fonts outlive this call. GDI calls do not re-enter.
        unsafe {
            let hdc = BeginPaint(self.hwnd(), &mut ps);
            // Only what the update rectangle touches is worked out and drawn: a hovered
            // drive button or a changed mark count must not cost the texts of both
            // panels (the footer counts every entry of its folder).
            let dirty = |r: &RECT| rects_touch(r, &ps.rcPaint);
            FillRect(hdc, &splitter, theme.brushes.splitter);
            let old_font = SelectObject(hdc, HGDIOBJ(theme.font.0));
            SetBkMode(hdc, TRANSPARENT);
            for (idx, p) in self.panels.iter().enumerate() {
                let r = p.rects.get();
                let st = p.st();
                let active = idx == self.active.get();
                let (bar_brush, bar_text) = if active {
                    (theme.brushes.active_bg, pal.active_text)
                } else {
                    (theme.brushes.status_bg, pal.text)
                };

                // Drive bar and drive info bar.
                let hot = self
                    .hot_top
                    .get()
                    .filter(|(i, _)| *i == idx)
                    .map(|(_, h)| h);
                if dirty(&r.drivebar) {
                    drivebar::paint_drive_bar(
                        hdc,
                        r.drivebar,
                        &self.drives.borrow(),
                        self.current_slot(idx),
                        match hot {
                            Some(TopHot::Drive(s)) => Some(s),
                            _ => None,
                        },
                        &theme,
                        &self.drive_icons,
                    );
                }
                if dirty(&r.infobar) {
                    let info = p
                        .drive_info
                        .try_borrow()
                        .ok()
                        .and_then(|i| i.as_ref().filter(|i| i.total > 0).map(drivebar::info_text))
                        .unwrap_or_default();
                    drivebar::paint_info_bar(
                        hdc,
                        r.infobar,
                        &info,
                        match hot {
                            Some(TopHot::Info(b)) => Some(b),
                            _ => None,
                        },
                        &theme,
                    );
                }

                if dirty(&r.pathbar) {
                    FillRect(hdc, &r.pathbar, bar_brush);
                    SetTextColor(hdc, bar_text);
                    let path = match &st.terminal {
                        Some(t) => t.caption(),
                        None => st.shown_path().map(|x| x.to_string()).unwrap_or_default(),
                    };
                    let mut rc = RECT {
                        left: r.pathbar.left + pad,
                        right: r.pathbar.right - pad,
                        ..r.pathbar
                    };
                    draw_text(
                        hdc,
                        &path,
                        &mut rc,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_PATH_ELLIPSIS,
                    );
                }

                if dirty(&r.footer) {
                    FillRect(hdc, &r.footer, theme.brushes.status_bg);
                    let (footer, color) = footer_text(&st, &theme);
                    SetTextColor(hdc, color);
                    let mut rc = RECT {
                        left: r.footer.left + pad,
                        right: r.footer.right - pad,
                        ..r.footer
                    };
                    draw_text(
                        hdc,
                        &footer,
                        &mut rc,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                    );
                }
            }
            self.paint_banner(hdc, &theme);
            // Command line row: prompt on the left, the combo box paints itself.
            let cmd_row = self.cmd_row.get();
            if dirty(&cmd_row) {
                FillRect(hdc, &cmd_row, theme.brushes.status_bg);
                let prompt = self.prompt_text();
                SetTextColor(hdc, pal.text);
                let mut rc = RECT {
                    left: cmd_row.left + pad,
                    right: self.prompt_rect.get().right - pad / 2,
                    ..cmd_row
                };
                draw_text(
                    hdc,
                    &prompt,
                    &mut rc,
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_PATH_ELLIPSIS,
                );
            }
            if dirty(&self.button_row.get()) {
                cmdbar::paint_buttons(
                    hdc,
                    self.button_row.get(),
                    &cmdbar::labels(&self.keymap.borrow()),
                    &theme,
                    self.hot_button.get(),
                    self.pressed_button.get(),
                );
            }
            SelectObject(hdc, old_font);
            let _ = EndPaint(self.hwnd(), &ps);
        }
    }

    /// Environment details shown in the About box (F1), useful for bug reports.
    fn diagnostics(&self) -> String {
        let t = self.theme.borrow();
        let mode = self.settings.borrow().theme_mode.as_str();
        let effective = if t.is_dark { "dark" } else { "light" };
        let title_bar = match self.dark.title_bar_status() {
            TitleBarStatus::NotTried => "not set".to_string(),
            TitleBarStatus::Attribute(a) => format!("DWM attribute {a}"),
            TitleBarStatus::Unsupported if self.caption.is_on() => {
                "painted by the app (Windows has no dark one here)".to_string()
            }
            TitleBarStatus::Unsupported => "unsupported on this build (light)".to_string(),
        };
        let undoc = match self.dark.undoc_status() {
            UndocStatus::Active => "active",
            UndocStatus::DisabledInSettings => "disabled in settings",
            UndocStatus::Unavailable => "unavailable (light fallback)",
        };
        let comctl = match self.comctl_version {
            Some((major, minor)) => format!("{major}.{minor}"),
            None => "unknown".to_string(),
        };
        let location = match &self.settings_location {
            Some(loc) if loc.kind == LocationKind::Portable => "portable (next to exe)",
            Some(_) => "%APPDATA% fallback",
            None => "none",
        };
        let mut text = format!(
            "Windows build: {build}\r\n\
             Theme: {effective} (mode: {mode})\r\n\
             Title bar: {title_bar}\r\n\
             Undocumented dark mode: {undoc}\r\n\
             DPI: {dpi} ({pct}%), Per-Monitor V2: {pmv2}\r\n\
             Common Controls: {comctl}\r\n\
             Settings location: {location}",
            build = match (self.dark.real_build(), self.dark.build()) {
                (real, acted) if real != acted => format!("{real} (acting as {acted})"),
                (real, _) => real.to_string(),
            },
            dpi = t.dpi,
            pct = t.dpi * 100 / 96,
            pmv2 = if self.dpi_awareness_v2 {
                "yes"
            } else {
                "NO (manifest problem)"
            },
        );
        if let Some(err) = self.settings_error.borrow().as_ref() {
            text.push_str(&format!("\r\nSettings error: {err}"));
        }
        text
    }
}

/// Whether two rectangles share any pixel (an empty one shares none).
fn rects_touch(a: &RECT, b: &RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

fn footer_text(st: &TabState, theme: &Theme) -> (String, COLORREF) {
    let pal = &theme.palette;
    if let Some(err) = &st.error {
        return (err.clone(), pal.error);
    }
    if let Some(pending) = &st.pending {
        return (format!("Loading {}...", pending.path), pal.text_dim);
    }
    let s = st.model.stats();
    let mut text = format!(
        "{} / {} in {} / {} files, {} / {} dirs",
        short_size(s.marked_size),
        short_size(s.total_size),
        group_thousands(s.marked_files as u64),
        group_thousands(s.files as u64),
        group_thousands(s.marked_dirs as u64),
        group_thousands(s.dirs as u64),
    );
    if st.filter_mode || !st.model.filter_text().is_empty() {
        text = format!(
            "Filter: {}{}  ({} hidden)   {text}",
            st.model.filter_text(),
            if st.filter_mode { "_" } else { "" },
            group_thousands(st.model.hidden_by_filter() as u64),
        );
    }
    if let Some(map) = &st.cmp {
        text = format!("{}   {text}", compare_summary(map));
    }
    if st.sizing {
        text.push_str("  (calculating folder sizes...)");
    }
    if st.loading {
        (format!("{text}  (loading...)"), pal.text_dim)
    } else {
        (text, pal.text_dim)
    }
}

/// Folders still being compared keep the result of the previous run meanwhile (a busy
/// folder refreshes often; its subfolders would otherwise never stop "comparing").
fn carry_states(new: &mut HashMap<Box<[u16]>, CmpState>, old: &HashMap<Box<[u16]>, CmpState>) {
    for (name, state) in new.iter_mut() {
        if *state == CmpState::Pending
            && let Some(&prev @ (CmpState::Same | CmpState::Differs)) = old.get(name)
        {
            *state = prev;
        }
    }
}

/// What the panels show for a folder compare.
#[derive(Debug)]
enum Shown {
    Folders(WPath, WPath),
    /// A panel is (re)loading: nothing to compare yet.
    Loading,
    /// Not two disk folders.
    Refused,
}

#[derive(Debug, PartialEq, Eq)]
enum CompareStep {
    Recompute,
    Keep,
    Off,
}

/// What a running compare of `run` does when the panels show `now`.
fn compare_step(run: (&WPath, &WPath), now: &Shown) -> CompareStep {
    let same = |a: &WPath, b: &WPath| sort::cmp_ignore_case(a.as_wide(), b.as_wide()).is_eq();
    match now {
        Shown::Folders(l, r) if same(l, run.0) && same(r, run.1) => CompareStep::Recompute,
        Shown::Loading => CompareStep::Keep,
        _ => CompareStep::Off,
    }
}

/// Two folders can be compared or synchronized: not the same, neither inside the other.
fn folders_ok(left: &WPath, right: &WPath) -> bool {
    use sc_core::copy::names::is_inside;
    !is_inside(left, right) && !is_inside(right, left)
}

/// Text color of an entry in folder compare; None keeps the normal color.
fn cmp_color(state: Option<CmpState>, pal: &crate::theme::Palette) -> Option<COLORREF> {
    match state? {
        CmpState::OnlyHere => Some(pal.cmp_only),
        CmpState::Newer => Some(pal.cmp_newer),
        CmpState::Differs => Some(pal.cmp_differs),
        CmpState::Older => Some(pal.list_dim),
        CmpState::Same | CmpState::Pending => None,
    }
}

/// "Compare: 2 only here, 1 newer, 1 differ" for the footer.
fn compare_summary(map: &HashMap<Box<[u16]>, CmpState>) -> String {
    let count = |s: CmpState| map.values().filter(|v| **v == s).count();
    let mut text = format!(
        "Compare: {} only here, {} newer, {} differ",
        count(CmpState::OnlyHere),
        count(CmpState::Newer),
        count(CmpState::Differs)
    );
    if count(CmpState::Pending) > 0 {
        text.push_str(" (comparing folders...)");
    }
    text
}

fn items_text(n: usize) -> String {
    if n == 1 {
        "1 item".to_string()
    } else {
        format!("{n} items")
    }
}

/// The synchronization question.
fn sync_question(left: &WPath, right: &WPath, d: &TreeDiff) -> String {
    let mut text = format!(
        "Synchronize these folders?\n\n{left}\n{right}\n\nTo the right: {} ({})\nTo the left: {} ({})",
        items_text(d.to_right().len()),
        short_size(d.bytes_to_right),
        items_text(d.to_left().len()),
        short_size(d.bytes_to_left),
    );
    if !d.differ.is_empty() {
        text.push_str(&format!(
            "\nSame time, different size (left alone): {}",
            items_text(d.differ.len())
        ));
    }
    if !d.skipped.is_empty() {
        text.push_str(&format!(
            "\nNot compared (links, unreadable folders): {}",
            items_text(d.skipped.len())
        ));
    }
    text.push_str("\n\nNewer files replace older ones. Nothing is deleted.");
    text
}

/// When there is nothing to copy.
fn sync_nothing_text(d: &TreeDiff) -> String {
    let mut text = if d.differ.is_empty() {
        "The folders are identical.".to_string()
    } else {
        format!(
            "Nothing to copy. Same time, different size (left alone): {}.",
            items_text(d.differ.len())
        )
    };
    if !d.skipped.is_empty() {
        text.push_str(&format!(
            " Not compared (links, unreadable folders): {}.",
            items_text(d.skipped.len())
        ));
    }
    text
}

/// The status text for a writing command refused inside an archive.
fn read_only_text() -> String {
    "Archives are read-only".to_string()
}

/// Lists a folder inside an archive on a worker thread: the archive's index (cached) gives
/// the entries, sent as one batch like a directory listing. Stale results are dropped by
/// the generation check, like any listing; `cancel` stops an index build the tab left.
#[allow(clippy::too_many_arguments)]
fn spawn_archive_listing(
    req: ListRequest,
    loc: ArchiveLoc,
    password: Option<sc_core::archive::Password>,
    index_slot: IndexSlot,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    tx: std::sync::mpsc::Sender<ListEvent>,
    hwnd_raw: isize,
) {
    let ListRequest {
        tag,
        generation,
        current,
        ..
    } = req;
    let fail_tx = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("sc-archive-list".into())
        .spawn(move || {
            let events = match sc_core::archive::index_for(&loc.archive, password.as_ref(), &cancel)
            {
                Ok(index) => match index.list(&loc.inner) {
                    Some(list) => {
                        *index_slot
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            Some(index.clone());
                        vec![
                            ListEvent::Batch {
                                tag,
                                generation,
                                entries: list.iter().map(|e| e.entry.clone()).collect(),
                            },
                            ListEvent::Done { tag, generation },
                        ]
                    }
                    None => vec![ListEvent::Failed {
                        tag,
                        generation,
                        hresult: E_PATH_NOT_FOUND,
                    }],
                },
                Err(hresult) => vec![ListEvent::Failed {
                    tag,
                    generation,
                    hresult,
                }],
            };
            if current.load(Ordering::Acquire) != generation {
                return;
            }
            for ev in events {
                if tx.send(ev).is_ok() {
                    post(hwnd_raw, WM_APP_LISTING, 0, 0);
                }
            }
        });
    // No thread: the tab hears of it like of any failed listing, instead of loading forever.
    if spawned.is_err() {
        const E_OUTOFMEMORY: i32 = 0x8007_000E_u32 as i32;
        let failed = ListEvent::Failed {
            tag,
            generation,
            hresult: E_OUTOFMEMORY,
        };
        if fail_tx.send(failed).is_ok() {
            post(hwnd_raw, WM_APP_LISTING, 0, 0);
        }
    }
}

/// What the network place shows when it finds no computer.
const NETWORK_EMPTY_TEXT: &str = "No computers found (network discovery may be off). \
                                  Type \\\\computer or \\\\computer\\share in the command line.";

const NETWORK_READ_ONLY_TEXT: &str =
    "The network and computers list places, not files: open a share to work with files";

/// Lists the network (its computers: found by discovery, of connected drives, and
/// `visited` this session) or a computer (its shares) on a worker thread, like a folder:
/// the result comes back as list events, checked against the tab's generation.
fn spawn_network_listing(
    req: ListRequest,
    visited: Vec<String>,
    tx: std::sync::mpsc::Sender<ListEvent>,
    hwnd_raw: isize,
) {
    let ListRequest {
        tag,
        generation,
        path,
        current,
        ..
    } = req;
    let fail_tx = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("sc-network-list".into())
        .spawn(move || {
            let listed = match path.net_level() {
                Some(NetLevel::Network) => {
                    let _com = ComApartment::init_sta();
                    let mut names = sc_shell::network::computers().unwrap_or_default();
                    for n in sc_core::network::connected_computers()
                        .into_iter()
                        .chain(visited)
                    {
                        if !names.iter().any(|m| m.eq_ignore_ascii_case(&n)) {
                            names.push(n);
                        }
                    }
                    const ATTR_DIRECTORY: u32 = 0x10;
                    Ok(names
                        .iter()
                        .map(|n| {
                            let wide: Vec<u16> = n.encode_utf16().collect();
                            Entry::new(&wide, 0, 0, ATTR_DIRECTORY)
                        })
                        .collect())
                }
                _ => sc_core::network::shares(&path),
            };
            if current.load(Ordering::Acquire) != generation {
                return;
            }
            let events = match listed {
                Ok(entries) => vec![
                    ListEvent::Batch {
                        tag,
                        generation,
                        entries,
                    },
                    ListEvent::Done { tag, generation },
                ],
                Err(hresult) => vec![ListEvent::Failed {
                    tag,
                    generation,
                    hresult,
                }],
            };
            for ev in events {
                if tx.send(ev).is_ok() {
                    post(hwnd_raw, WM_APP_LISTING, 0, 0);
                }
            }
        });
    if spawned.is_err() {
        const E_OUTOFMEMORY: i32 = 0x8007_000E_u32 as i32;
        let failed = ListEvent::Failed {
            tag,
            generation,
            hresult: E_OUTOFMEMORY,
        };
        if fail_tx.send(failed).is_ok() {
            post(hwnd_raw, WM_APP_LISTING, 0, 0);
        }
    }
}

/// PostMessageW from any thread with a window handle carried as isize.
fn post(hwnd_raw: isize, msg: u32, wparam: usize, lparam: isize) {
    // SAFETY: PostMessageW is thread-safe; a stale HWND after shutdown just fails.
    unsafe {
        let _ = PostMessageW(
            Some(HWND(hwnd_raw as _)),
            msg,
            WPARAM(wparam),
            LPARAM(lparam),
        );
    }
}

/// HRESULTs meaning "this folder does not exist (any more)".
/// How many archives `known_archives` holds.
const MAX_KNOWN_ARCHIVES: usize = 64;

/// Adds `archive` to `known`; when that is too many, drops the oldest one for which
/// `keep` is false.
fn remember_in(known: &mut Vec<WPath>, archive: &WPath, keep: &dyn Fn(&WPath) -> bool) {
    if known.contains(archive) {
        return;
    }
    known.push(archive.clone());
    if known.len() > MAX_KNOWN_ARCHIVES
        && let Some(i) = known.iter().position(|a| !keep(a))
    {
        known.remove(i);
    }
}

/// How a saved tab is opened: cursor and scroll as saved. A tab inside an archive that
/// is gone climbs to the nearest existing parent (the archive's folder), not the drive root.
fn restored_nav_opts(t: &TabSession) -> NavOpts {
    NavOpts {
        focus: (!t.cursor.is_empty()).then(|| t.cursor.encode_utf16().collect()),
        scroll_top: Some(t.top),
        climb_on_fail: t.archive.is_some(),
        ..NavOpts::default()
    }
}

fn is_gone(hr: i32) -> bool {
    const GONE: [u32; 3] = [
        0x8007_0002, // ERROR_FILE_NOT_FOUND
        0x8007_0003, // ERROR_PATH_NOT_FOUND
        0x8007_0043, // ERROR_BAD_NET_NAME
    ];
    GONE.contains(&(hr as u32))
}

fn contains(r: &RECT, pt: POINT) -> bool {
    pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom
}

fn point_from_lparam(lparam: LPARAM) -> POINT {
    // Signed 16-bit coordinates (negative while dragging outside the window).
    POINT {
        x: (lparam.0 & 0xFFFF) as u16 as i16 as i32,
        y: ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32,
    }
}

/// Current attributes of `base\\name` as an entry with the same (possibly relative)
/// name, or None if it is gone.
fn stat_entry(base: &WPath, name: &[u16]) -> Option<Entry> {
    use windows::Win32::Storage::FileSystem::{
        GetFileAttributesExW, GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA,
    };
    let path = base.join(name).to_extended();
    let mut data = WIN32_FILE_ATTRIBUTE_DATA::default();
    // SAFETY: NUL-terminated path; data is the struct GetFileExInfoStandard fills.
    unsafe {
        GetFileAttributesExW(
            PCWSTR(path.as_ptr()),
            GetFileExInfoStandard,
            &mut data as *mut _ as *mut _,
        )
    }
    .ok()?;
    let size = (u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow);
    let t = data.ftLastWriteTime;
    let mtime = (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    Some(Entry::new(name, size, mtime, data.dwFileAttributes))
}

/// Starts `program` (F4's editor) with `args` on a separate thread (ShellExecute can
/// block), by its full path: a bare name is never looked up in `dir`, the folder of the
/// file being edited (see `programs`). Windows shows its own error message if the
/// program cannot be started.
fn run_program(program: String, args: String, dir: Option<WPath>) {
    let _ = std::thread::Builder::new()
        .name("sc-run".into())
        .spawn(move || {
            let _com = ComApartment::init_sta();
            if let Some(problem) = start_editor(&program, &args, dir.as_ref()) {
                error_box(&problem);
            }
        });
}

/// Starts the editor `program` with `args` in `dir`, like a command line program
/// (`launch`): by its full path, Windows showing nothing itself. The message to show when
/// it was not started; None when it was, or when the user refused it.
fn start_editor(program: &str, args: &str, dir: Option<&WPath>) -> Option<String> {
    let Some(full) = programs::locate(program, None) else {
        return Some(format!(
            "Cannot find the editor {program}.\nGive its full path in the settings."
        ));
    };
    let e = shell_execute_as(&full, args, dir, false, SW_SHOWNORMAL).err()?;
    editor_start_problem(
        &full,
        e.code().0 as u32,
        &e.message(),
        programs::from_internet(&full),
    )
}

/// What to say when Windows did not start the editor `program`: its own `message` for the
/// error `code`, and for a program marked as downloaded (`from_internet`) how to allow it,
/// since Windows cancels those without a word. None for a cancelled start of a program
/// without the mark: the user refused a UAC prompt.
fn editor_start_problem(
    program: &str,
    code: u32,
    message: &str,
    from_internet: bool,
) -> Option<String> {
    const CANCELLED: u32 = 0x8007_04C7; // ERROR_CANCELLED
    let mut text = match (code == CANCELLED, from_internet) {
        (true, false) => return None,
        (true, true) => format!("Windows did not start the editor {program}."),
        (false, _) => format!("Cannot start the editor {program}:\n{message}"),
    };
    if from_internet {
        text.push_str(
            "\n\nThe file is marked as downloaded from the internet, and Windows may refuse \
             to start it. If you trust it, open its Properties in Explorer and tick Unblock.",
        );
    }
    Some(text)
}

/// Opens a file with its associated program on a separate thread: ShellExecute can block
/// (slow handlers, network paths) and must not freeze the UI.
fn shell_open(file: WPath, dir: WPath) {
    let _ = std::thread::Builder::new()
        .name("sc-shell-open".into())
        .spawn(move || {
            // Shell handlers expect an STA. If COM fails we still try: many handlers work.
            let _com = ComApartment::init_sta();
            let file = file.to_shell_display_nul();
            let dir = dir.to_shell_display_nul();
            // SAFETY: NUL-terminated strings that outlive the call.
            unsafe {
                ShellExecuteW(
                    None,
                    w!("open"),
                    PCWSTR(file.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR(dir.as_ptr()),
                    SW_SHOWNORMAL,
                );
            }
        });
}

/// Width of `text` in the theme's UI font.
fn measure_text(hwnd: HWND, theme: &Theme, text: &str) -> i32 {
    let mut buf: Vec<u16> = text.encode_utf16().collect();
    let mut rc = RECT::default();
    // SAFETY: window DC released below; the previous font is restored before release.
    unsafe {
        let hdc = GetDC(Some(hwnd));
        if hdc.is_invalid() {
            return 0;
        }
        let old = SelectObject(hdc, HGDIOBJ(theme.font.0));
        DrawTextW(
            hdc,
            &mut buf,
            &mut rc,
            DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(hdc, old);
        ReleaseDC(Some(hwnd), hdc);
    }
    rc.right - rc.left
}

/// ShellExecuteExW with a normal window; with `show_errors` false Windows shows no error
/// dialog.
fn shell_execute(file: &str, params: &str, dir: &WPath, show_errors: bool) -> Result<()> {
    shell_execute_as(file, params, Some(dir), show_errors, SW_SHOWNORMAL)
}

/// `shell_execute` with the window `show` asks for; without `dir`, in the app's own
/// current folder.
fn shell_execute_as(
    file: &str,
    params: &str,
    dir: Option<&WPath>,
    show_errors: bool,
    show: SHOW_WINDOW_CMD,
) -> Result<()> {
    let file = wide(file);
    let params = wide(params);
    let dir = dir.map(WPath::to_shell_display_nul);
    let mut mask = SEE_MASK_NOASYNC;
    if !show_errors {
        mask |= SEE_MASK_FLAG_NO_UI;
    }
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: mask,
        lpVerb: w!("open"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        lpDirectory: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
        nShow: show.0,
        ..Default::default()
    };
    // SAFETY: info is fully initialized; its strings outlive the call.
    unsafe { ShellExecuteExW(&mut info) }
}

/// Starts a command line program in `dir` on a separate thread (ShellExecute can block).
/// The program is started by its full path: a bare name from the system folders, `PATH`
/// or App Paths, never from `dir`, where a file of that name may have been planted; only
/// a name with a folder part (`.\tool`) is taken from `dir`. A URL or protocol
/// (`https:`, `ms-settings:`) is handed to the shell as typed. Anything else is retried as
/// a cmd.exe command (`dir`, `echo`, ...), in a console that stays open so the output can
/// be read. `keep_open` goes there directly.
fn launch(program: String, args: String, line: String, dir: WPath, keep_open: bool) {
    const NOT_FOUND: [u32; 2] = [0x8007_0002, 0x8007_0003]; // file / path not found
    const CANCELLED: u32 = 0x8007_04C7; // ERROR_CANCELLED (UAC prompt refused)
    let _ = std::thread::Builder::new()
        .name("sc-cmdline".into())
        .spawn(move || {
            let _com = ComApartment::init_sta();
            let target = programs::locate(&program, Some(&dir))
                .or_else(|| program.contains(':').then(|| program.clone()));
            if let Some(program) = target.filter(|_| !keep_open) {
                match shell_execute(&program, &args, &dir, false) {
                    Ok(()) => return,
                    Err(e) if NOT_FOUND.contains(&(e.code().0 as u32)) => {}
                    Err(e) if e.code().0 as u32 == CANCELLED => return,
                    Err(e) => {
                        // No association, access denied, ...: say so, no cmd.exe retry.
                        error_box(&format!("Cannot start {program}:\n{}", e.message()));
                        return;
                    }
                }
            }
            let Some(shell) = programs::comspec() else {
                error_box("Cannot find cmd.exe.");
                return;
            };
            let _ = shell_execute(&shell, &command::console_args(&line), &dir, true);
        });
}

/// Root of the volume holding `path`, as the volume APIs want it (`C:\`, `\\srv\share\`).
fn volume_root(path: &WPath) -> String {
    let mut root = path.root().to_string();
    if !root.ends_with('\\') {
        root.push('\\');
    }
    root
}

/// Upper-case drive letter of a drive path (None for UNC paths).
fn drive_letter(path: &WPath) -> Option<char> {
    let w = path.as_wide();
    match (w.first(), w.get(1)) {
        (Some(&c), Some(&colon)) if colon == u16::from(b':') && c < 128 => {
            Some((c as u8 as char).to_ascii_uppercase())
        }
        _ => None,
    }
}

/// Keys that can give a character for the Ctrl+Alt quick search (letters, digits, OEM keys
/// such as the Cyrillic letters on punctuation positions).
fn is_char_key(vk: VIRTUAL_KEY) -> bool {
    matches!(vk.0, 0x30..=0x39 | 0x41..=0x5A | 0xBA..=0xC0 | 0xDB..=0xDF | 0xE2)
}

/// Applies attribute changes; reports failures in one message box at the end.
fn set_attributes(paths: &[WPath], set: u32, clear: u32) {
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAGS_AND_ATTRIBUTES, GetFileAttributesW, INVALID_FILE_ATTRIBUTES, SetFileAttributesW,
    };
    // Bits SetFileAttributes accepts; the rest (directory, reparse, ...) are read-only.
    const SETTABLE: u32 = 0x1 | 0x2 | 0x4 | 0x20 | 0x100 | 0x1000 | 0x2000;
    const NORMAL: u32 = 0x80;
    let mut failed = 0usize;
    let mut first_error = String::new();
    for p in paths {
        let ext = p.to_extended();
        // SAFETY: NUL-terminated path.
        let old = unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) };
        let result = if old == INVALID_FILE_ATTRIBUTES {
            Err(windows::core::Error::from_thread())
        } else {
            let mut new = ((old & SETTABLE) & !clear) | set;
            if new == 0 {
                new = NORMAL;
            }
            // SAFETY: NUL-terminated path.
            unsafe { SetFileAttributesW(PCWSTR(ext.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(new)) }
        };
        if let Err(e) = result {
            failed += 1;
            if first_error.is_empty() {
                first_error = format!("{p}: {}", e.message());
            }
        }
    }
    if failed > 0 {
        let text = wide(&format!(
            "Could not change the attributes of {failed} item(s).\n\n{first_error}"
        ));
        // SAFETY: NUL-terminated strings that outlive the call.
        unsafe {
            crate::util::message_box(
                None,
                PCWSTR(text.as_ptr()),
                APP_TITLE,
                MB_OK | MB_ICONWARNING | MB_SETFOREGROUND,
            );
        }
    }
}

/// The user's Desktop folder (follows a OneDrive or GPO redirection).
fn desktop_folder() -> Option<WPath> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    // SAFETY: the returned string is freed with CoTaskMemFree as documented.
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        WPath::parse(&s?)
    }
}

/// Opens a console in `dir`: cmd.exe, or PowerShell 7 (pwsh.exe) if installed, else the
/// Windows PowerShell 5.1 that ships with Windows. Each is started by its full path, never
/// looked up in `dir` (see `programs`).
fn open_console(dir: WPath, powershell: bool) {
    let _ = std::thread::Builder::new()
        .name("sc-console".into())
        .spawn(move || {
            let _com = ComApartment::init_sta();
            if powershell {
                let pwsh = programs::locate("pwsh.exe", None);
                if pwsh.is_some_and(|p| shell_execute(&p, "-NoLogo", &dir, false).is_ok()) {
                    return;
                }
                match programs::system_program(r"WindowsPowerShell\v1.0\powershell.exe") {
                    Some(ps) => {
                        let _ = shell_execute(&ps, "-NoLogo", &dir, true);
                    }
                    None => error_box("Cannot find PowerShell."),
                }
            } else {
                match programs::comspec() {
                    Some(shell) => {
                        let _ = shell_execute(&shell, "", &dir, true);
                    }
                    None => error_box("Cannot find cmd.exe."),
                }
            }
        });
}

/// An error message box of its own (for the worker threads that start programs).
fn error_box(text: &str) {
    let text = wide(text);
    // SAFETY: NUL-terminated strings that outlive the call.
    unsafe {
        crate::util::message_box(
            None,
            PCWSTR(text.as_ptr()),
            APP_TITLE,
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        );
    }
}

fn wpath_is_dir(path: &WPath) -> bool {
    if path.is_remote() {
        return false; // not for Windows to say
    }
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, GetFileAttributesW, INVALID_FILE_ATTRIBUTES,
    };
    let p = path.to_extended();
    // SAFETY: NUL-terminated path.
    let attrs = unsafe { GetFileAttributesW(PCWSTR(p.as_ptr())) };
    attrs != INVALID_FILE_ATTRIBUTES && attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0
}

/// What a drive button's context menu is for: the drive's root (`C:\`); the network
/// button has none.
fn drive_menu_path(slot: DriveSlot) -> Option<Vec<u16>> {
    match slot {
        DriveSlot::Drive(letter) => Some(
            format!("{}:\\", letter.to_ascii_uppercase())
                .encode_utf16()
                .collect(),
        ),
        DriveSlot::Network | DriveSlot::Ssh | DriveSlot::Adb => None,
    }
}

/// The folder a drive button opens in a panel, as in Total Commander: the root for the
/// drive the panel already shows; else the folder the other panel shows on that drive
/// (`other`, on disk); else the panel's own last folder there; else the root.
fn drive_target(
    letter: char,
    shows_this_drive: bool,
    other: Option<&WPath>,
    last_here: Option<&WPath>,
) -> WPath {
    let root = WPath::parse(&format!("{}:\\", letter.to_ascii_uppercase()))
        .expect("a drive root is a valid path");
    if shows_this_drive {
        return root;
    }
    let on_drive = |p: &&WPath| drive_letter(p).is_some_and(|d| d.eq_ignore_ascii_case(&letter));
    other
        .filter(on_drive)
        .or(last_here)
        .cloned()
        .unwrap_or(root)
}

/// The last component of `path` (an archive's file name, say), or the whole path for a
/// root.
fn leaf_name(path: &WPath) -> String {
    path.parent().map_or_else(
        || path.to_string(),
        |(_, name)| String::from_utf16_lossy(&name),
    )
}

/// The words for an HRESULT: the archive code's own text, else Windows' message.
pub(crate) fn hresult_text(hr: i32) -> String {
    sc_core::archive::error_text(hr).map_or_else(
        || {
            windows::core::Error::from_hresult(HRESULT(hr))
                .message()
                .trim_end()
                .to_string()
        },
        str::to_string,
    )
}

/// Whether opening a file named `name` runs code (a program, a script, a shortcut or an
/// installer) rather than showing a document.
fn runs_code(name: &str) -> bool {
    const RUNS: &[&str] = &[
        "exe",
        "com",
        "bat",
        "cmd",
        "ps1",
        "psm1",
        "vbs",
        "vbe",
        "js",
        "jse",
        "wsf",
        "wsh",
        "msi",
        "msp",
        "scr",
        "pif",
        "lnk",
        "url",
        "hta",
        "cpl",
        "jar",
        "reg",
        "appx",
        "msix",
        "appref-ms",
    ];
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| RUNS.iter().any(|r| r.eq_ignore_ascii_case(ext)))
}

/// The working folder for programs started while `shown` is shown: `shown` itself, or
/// the folder holding `archive` when `shown` is inside it.
fn working_folder(shown: &WPath, archive: Option<&WPath>) -> WPath {
    match archive.and_then(|a| a.parent()) {
        Some((folder, _)) => folder,
        None => shown.clone(),
    }
}

/// Whether a rename typed in the folder `typed_in` still applies to the panel, which
/// shows `shown` now: not after a tab switch or navigation, where the same name would be
/// another item.
fn rename_applies(shown: Option<&WPath>, typed_in: &WPath) -> bool {
    shown == Some(typed_in)
}

/// Whether a refresh may start, given the navigation pending in the panel (`Some(quiet)`).
/// A refresh replaces it; one to another folder must not be cancelled by a refresh after
/// an operation, and its listing will be fresh anyway.
fn refresh_may_start(pending_quiet: Option<bool>) -> bool {
    pending_quiet.is_none_or(|quiet| quiet)
}

/// What "Update and exit" does when an archive update finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExitStep {
    /// More updates are running.
    Wait,
    Exit,
    /// Something else is up (another copy, a dialog): exiting by itself now would close
    /// the window under it, so the user is left to exit.
    GiveUp,
}

fn exit_after_update(saving: bool, other_jobs: usize, window_enabled: bool) -> ExitStep {
    if saving {
        ExitStep::Wait
    } else if other_jobs == 0 && window_enabled {
        ExitStep::Exit
    } else {
        ExitStep::GiveUp
    }
}

/// Why Windows should wait before ending the session, if anything is running: shown by
/// Windows on its "these apps are preventing shutdown" screen.
fn busy_reason(copy_jobs: usize, shell_ops: usize, archive_edits: usize) -> Option<String> {
    let mut parts = Vec::new();
    if copy_jobs > 0 {
        parts.push(format!("{copy_jobs} copy or move operation(s) running"));
    }
    if shell_ops > 0 {
        parts.push(format!("{shell_ops} Windows file operation(s) running"));
    }
    if archive_edits > 0 {
        parts.push(format!(
            "{archive_edits} file(s) opened from an archive not saved back"
        ));
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

/// The files of a search results tab, checked again on a worker (`refresh_feed`).
struct Restat {
    panel: usize,
    /// The check this answers; only the latest one per panel is shown.
    token: u64,
    base: WPath,
    entries: Vec<Entry>,
    focus: Option<Vec<u16>>,
}

/// Why `name` (trimmed) cannot be the name of a new file in the panel's folder, if it
/// cannot.
fn new_file_name_problem(name: &str) -> Option<String> {
    if name.contains(['\\', '/']) {
        return Some("a name only, without folders".into());
    }
    inline_edit::check_name(name).err().map(|p| p.to_string())
}

/// Every path a shell operation is given.
fn op_paths(op: &FileOp) -> impl Iterator<Item = &[u16]> {
    let (many, one): (&[Vec<u16>], Option<&Vec<u16>>) = match op {
        FileOp::Copy { sources, dest, .. } | FileOp::Move { sources, dest, .. } => {
            (sources, Some(dest))
        }
        FileOp::Delete { sources, .. } => (sources, None),
        FileOp::Rename { source, .. } => (std::slice::from_ref(source), None),
        FileOp::NewFolder { parent, .. } | FileOp::NewFile { parent, .. } => (&[], Some(parent)),
    };
    many.iter().chain(one).map(Vec::as_slice)
}

/// Whether a finished refresh found the folder exactly as the panel shows it: the same
/// entries in the same order (a folder is listed in the same order each time, so a
/// difference in order alone only costs the full swap). Then nothing needs doing, which is
/// the usual end of the refresh after a file operation in the other panel, and of the one
/// the folder watcher asks for right after it. Only for a refresh that keeps the panel as
/// it is now (`keep_live`): any other listing resets marks and cursor.
fn refresh_found_nothing_new(
    opts: &NavOpts,
    same_folder: bool,
    shown: &[Entry],
    found: &[Entry],
) -> bool {
    opts.quiet && opts.keep_live && opts.scroll_top.is_none() && same_folder && shown == found
}

/// What a finished listing restores. A refresh of the folder still shown (`keep_live`)
/// takes the marks and the cursor's name from the panel as it is now: the user may have
/// changed them while the folder was read, and marks taken back would be acted on by the
/// next F8. A name the caller asked for (`focus`, a renamed file) still wins. Any other
/// listing puts the cursor on `focus` and marks nothing.
fn restore_after(
    focus: Option<Vec<u16>>,
    keep_live: bool,
    same_folder: bool,
    live_name: Option<Vec<u16>>,
    live_marks: NameSet,
) -> (Option<Vec<u16>>, Option<NameSet>) {
    if keep_live && same_folder {
        (focus.or(live_name), Some(live_marks))
    } else {
        (focus, None)
    }
}

/// The row a double click opens: the one clicked, which the first click has made the
/// cursor row. A click below the rows (`item` -1) clears the selection but leaves the
/// cursor where it was; it opens nothing.
fn double_clicked_row(item: i32, cursor: Option<usize>) -> Option<usize> {
    let row = usize::try_from(item).ok()?;
    (cursor == Some(row)).then_some(row)
}

fn draw_text(hdc: HDC, text: &str, rc: &mut RECT, format: DRAW_TEXT_FORMAT) {
    if text.is_empty() {
        return; // an empty Vec gives DrawTextW a dangling pointer
    }
    let mut buf: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: hdc is a valid paint DC; buf and rc are valid for the call.
    unsafe {
        DrawTextW(hdc, &mut buf, rc, format);
    }
}

/// The section name passed with WM_SETTINGCHANGE (lParam), if any.
fn setting_name(lparam: LPARAM) -> Option<String> {
    if lparam.0 == 0 {
        return None;
    }
    // SAFETY: for WM_SETTINGCHANGE a non-zero lParam is a NUL-terminated UTF-16 string.
    unsafe { PCWSTR(lparam.0 as *const u16).to_string().ok() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_editor_start_is_told() {
        const CANCELLED: u32 = 0x8007_04C7;
        let ed = r"C:\Tools\ed.exe";
        assert_eq!(
            editor_start_problem(ed, CANCELLED, "The operation was canceled.", false),
            None,
            "a UAC prompt the user refused needs no message"
        );
        // Windows cancels a downloaded program without a word: say why, and what to do.
        let blocked = editor_start_problem(ed, CANCELLED, "The operation was canceled.", true)
            .expect("a message");
        assert!(blocked.contains(ed), "{blocked}");
        assert!(blocked.contains("Unblock"), "{blocked}");
        let denied =
            editor_start_problem(ed, 0x8007_0005, "Access is denied.", false).expect("a message");
        assert!(denied.contains(ed), "{denied}");
        assert!(denied.contains("Access is denied."), "{denied}");
        assert!(!denied.contains("Unblock"), "{denied}");
    }

    #[test]
    fn an_editor_windows_does_not_start_gives_a_message() {
        let missing = r"C:\sc_no_such_dir\sc_no_such_editor.exe";
        let problem = start_editor(missing, "\"x.txt\"", None).expect("a message");
        assert!(problem.contains(missing), "{problem}");
        let unknown = start_editor("sc_no_such_editor_name", "", None).expect("a message");
        assert!(unknown.contains("Cannot find the editor"), "{unknown}");
    }

    #[test]
    fn new_file_names() {
        assert_eq!(new_file_name_problem("notes.txt"), None);
        assert_eq!(new_file_name_problem("без имени.md"), None);
        assert!(new_file_name_problem(r"sub\a.txt").is_some(), "no folders");
        assert!(new_file_name_problem("a/b").is_some(), "no folders");
        assert!(new_file_name_problem("a:b").is_some(), "not a valid name");
        assert!(new_file_name_problem("CON").is_some(), "a reserved name");
    }

    #[test]
    fn a_refresh_that_finds_the_same_entries_changes_nothing() {
        let e = |name: &str, size: u64| {
            let name: Vec<u16> = name.encode_utf16().collect();
            Entry::new(&name, size, 7, 0)
        };
        let shown = [e("a.txt", 1), e("b.txt", 2)];
        let refresh = NavOpts {
            quiet: true,
            keep_live: true,
            ..NavOpts::default()
        };
        let same = [e("a.txt", 1), e("b.txt", 2)];
        assert!(refresh_found_nothing_new(&refresh, true, &shown, &same));
        // Anything different is a real refresh: a size, a new or a missing file, the order.
        for found in [
            vec![e("a.txt", 1), e("b.txt", 3)],
            vec![e("a.txt", 1), e("b.txt", 2), e("c.txt", 0)],
            vec![e("a.txt", 1)],
            vec![e("b.txt", 2), e("a.txt", 1)],
        ] {
            assert!(!refresh_found_nothing_new(&refresh, true, &shown, &found));
        }
        // So is the refresh that climbed to another folder, and any plain navigation.
        assert!(!refresh_found_nothing_new(&refresh, false, &shown, &same));
        let plain = NavOpts::default();
        assert!(!refresh_found_nothing_new(&plain, true, &shown, &same));
        let reset = NavOpts {
            quiet: true,
            ..NavOpts::default()
        };
        assert!(!refresh_found_nothing_new(&reset, true, &shown, &same));
    }

    #[test]
    fn refresh_restores_the_marks_as_they_are_when_it_finishes() {
        let w = |s: &str| -> Vec<u16> { s.encode_utf16().collect() };
        let set = |names: &[&str]| -> HashSet<Box<[u16]>> {
            names.iter().map(|n| w(n).into_boxed_slice()).collect()
        };
        // C was unmarked and the cursor moved to B while the folder was read.
        let (focus, marks) = restore_after(None, true, true, Some(w("B")), set(&["A"]));
        assert_eq!(focus, Some(w("B")));
        assert_eq!(marks, Some(set(&["A"])));
        // A name the caller asked for (a renamed file) still wins.
        let (focus, _) = restore_after(Some(w("new")), true, true, Some(w("B")), set(&[]));
        assert_eq!(focus, Some(w("new")));
        // The refresh climbed to another folder: nothing of the old one is carried over.
        let (focus, marks) = restore_after(None, true, false, Some(w("B")), set(&["A"]));
        assert_eq!((focus, marks), (None, None));
        // A plain navigation puts the cursor where it was asked to and marks nothing.
        let (focus, marks) = restore_after(Some(w("x")), false, true, Some(w("B")), set(&["A"]));
        assert_eq!((focus, marks), (Some(w("x")), None));
    }

    #[test]
    fn a_drive_button_has_the_menu_of_its_root() {
        let w = |s: &str| -> Vec<u16> { s.encode_utf16().collect() };
        assert_eq!(drive_menu_path(DriveSlot::Drive('C')), Some(w(r"C:\")));
        assert_eq!(drive_menu_path(DriveSlot::Drive('e')), Some(w(r"E:\")));
        assert_eq!(drive_menu_path(DriveSlot::Network), None);
    }

    #[test]
    fn a_drive_opens_the_folder_the_other_panel_shows_there() {
        let p = |s: &str| WPath::parse(s).unwrap();
        let other = p(r"D:\Work\src");
        let last = p(r"D:\Old");
        // Like Total Commander: the other panel's folder on that drive comes first.
        assert_eq!(drive_target('D', false, Some(&other), Some(&last)), other);
        assert_eq!(drive_target('d', false, Some(&other), None), other);
        // The other panel is on another drive: this panel's last folder there, else root.
        let elsewhere = p(r"C:\Users");
        assert_eq!(
            drive_target('D', false, Some(&elsewhere), Some(&last)),
            last
        );
        assert_eq!(drive_target('D', false, Some(&elsewhere), None), p(r"D:\"));
        assert_eq!(drive_target('D', false, None, None), p(r"D:\"));
        // The drive this panel already shows: its root, as before.
        assert_eq!(
            drive_target('D', true, Some(&other), Some(&last)),
            p(r"D:\")
        );
    }

    #[test]
    fn shared_texts_for_names_and_errors() {
        let p = |s: &str| WPath::parse(s).unwrap();
        assert_eq!(leaf_name(&p(r"C:\x\a.zip")), "a.zip");
        assert_eq!(leaf_name(&p(r"C:\")), r"C:\", "a root names itself");
        // Archive errors have their own words; others come from Windows, without the
        // line break it ends them with.
        assert_eq!(
            hresult_text(sc_core::archive::E_READ_ONLY),
            sc_core::archive::error_text(sc_core::archive::E_READ_ONLY).unwrap()
        );
        let access = hresult_text(0x8007_0005_u32 as i32);
        assert!(!access.is_empty() && !access.ends_with('\n'), "{access:?}");
    }

    #[test]
    fn files_that_run_code_are_recognized() {
        for name in [
            "setup.exe",
            "RUN.BAT",
            "x.cmd",
            "s.ps1",
            "a.vbs",
            "b.js",
            "c.msi",
            "d.scr",
            "e.lnk",
            "f.hta",
            "g.com",
            "h.jar",
        ] {
            assert!(runs_code(name), "{name}");
        }
        for name in ["readme.txt", "photo.jpg", "doc.pdf", "exe", "a.exe.txt"] {
            assert!(!runs_code(name), "{name}");
        }
    }

    #[test]
    fn programs_start_in_a_folder_on_disk() {
        let p = |s: &str| WPath::parse(s).unwrap();
        assert_eq!(working_folder(&p(r"C:\x"), None), p(r"C:\x"));
        // Inside an archive: the folder holding it, not a path into it.
        assert_eq!(
            working_folder(&p(r"C:\x\a.zip\sub"), Some(&p(r"C:\x\a.zip"))),
            p(r"C:\x")
        );
    }

    #[test]
    fn a_rename_applies_only_where_it_was_typed() {
        let p = |s: &str| WPath::parse(s).unwrap();
        let here = p(r"C:\x");
        assert!(rename_applies(Some(&here), &here));
        // The tab was switched (to a zip with an entry of the same name, say).
        assert!(!rename_applies(Some(&p(r"C:\x\a.zip")), &here));
        assert!(!rename_applies(None, &here));
    }

    #[test]
    fn a_refresh_never_cancels_a_navigation_under_way() {
        // Nothing pending, or a refresh pending: refresh.
        assert!(refresh_may_start(None));
        assert!(refresh_may_start(Some(true)));
        // The user is going to another folder: that listing will be fresh anyway.
        assert!(!refresh_may_start(Some(false)));
    }

    #[test]
    fn update_and_exit_closes_only_when_nothing_else_is_up() {
        assert_eq!(exit_after_update(true, 0, true), ExitStep::Wait);
        assert_eq!(exit_after_update(false, 0, true), ExitStep::Exit);
        // Another copy is running, or a dialog is open: the user decides when to exit.
        assert_eq!(exit_after_update(false, 1, true), ExitStep::GiveUp);
        assert_eq!(exit_after_update(false, 0, false), ExitStep::GiveUp);
    }

    #[test]
    fn a_question_about_several_items_names_some() {
        let w = |s: &str| -> Vec<u16> { s.encode_utf16().collect() };
        assert_eq!(MainWindow::describe(&[w("a.txt")]), "\"a.txt\"");
        assert_eq!(
            MainWindow::describe(&[w("a"), w("b")]),
            "2 items (\"a\", \"b\")"
        );
        let many: Vec<Vec<u16>> = (0..7).map(|i| w(&format!("f{i}"))).collect();
        assert_eq!(
            MainWindow::describe(&many),
            "7 items (\"f0\", \"f1\", \"f2\" and 4 more)"
        );
    }

    #[test]
    fn shutdown_waits_for_running_work_and_says_what() {
        assert_eq!(busy_reason(0, 0, 0), None);
        let r = busy_reason(2, 0, 0).unwrap();
        assert!(r.contains("2 copy"), "{r}");
        let r = busy_reason(0, 1, 1).unwrap();
        assert!(r.contains("Windows") && r.contains("archive"), "{r}");
    }

    #[test]
    fn double_click_below_the_rows_opens_nothing() {
        assert_eq!(double_clicked_row(-1, Some(3)), None, "empty area");
        assert_eq!(double_clicked_row(3, Some(3)), Some(3));
        assert_eq!(
            double_clicked_row(2, Some(3)),
            None,
            "not the row the cursor is on"
        );
        assert_eq!(double_clicked_row(0, None), None);
    }

    #[test]
    fn restored_archive_tab_climbs_when_the_archive_is_gone() {
        let in_archive = TabSession {
            path: r"C:\x\a.zip\sub".into(),
            archive: Some((r"C:\x\a.zip".into(), "sub".into())),
            cursor: "f.txt".into(),
            ..TabSession::default()
        };
        let opts = restored_nav_opts(&in_archive);
        assert!(
            opts.climb_on_fail,
            "to the archive's folder, not the drive root"
        );
        assert_eq!(opts.focus, Some("f.txt".encode_utf16().collect()));
        let plain = TabSession {
            path: r"C:\x".into(),
            ..TabSession::default()
        };
        assert!(!restored_nav_opts(&plain).climb_on_fail);
    }

    #[test]
    fn known_archives_keep_the_ones_tabs_show() {
        let a = |n: usize| WPath::parse(&format!(r"C:\a{n}.zip")).unwrap();
        let mut known = Vec::new();
        let shown = a(0);
        for n in 0..=MAX_KNOWN_ARCHIVES + 5 {
            remember_in(&mut known, &a(n), &|p| *p == shown);
        }
        assert_eq!(known.len(), MAX_KNOWN_ARCHIVES);
        assert!(known.contains(&shown), "a tab still shows it");
        assert!(!known.contains(&a(1)), "the oldest unused one goes");
        assert!(known.contains(&a(MAX_KNOWN_ARCHIVES + 5)));
    }

    #[test]
    fn passwords_pruned_when_no_tab_shows_the_archive() {
        let a = WPath::parse(r"C:\x\a.rar").unwrap();
        let b = WPath::parse(r"C:\x\b.rar").unwrap();
        let mut p = Passwords::default();
        p.set(a.clone(), sc_core::archive::Password::new("1"));
        p.set(b.clone(), sc_core::archive::Password::new("2"));
        assert_eq!(p.prune(std::slice::from_ref(&a)), vec![b.clone()]);
        assert!(p.get(&b).is_none());
        assert_eq!(p.get(&a), Some(sc_core::archive::Password::new("1")));
        p.forget(&a);
        assert!(p.get(&a).is_none());
    }

    #[test]
    fn folder_results_carry_over_while_comparing_again() {
        let k = |s: &str| s.encode_utf16().collect::<Vec<u16>>().into_boxed_slice();
        let old: HashMap<Box<[u16]>, CmpState> = [
            (k("a"), CmpState::Same),
            (k("b"), CmpState::Differs),
            (k("c"), CmpState::Newer),
        ]
        .into_iter()
        .collect();
        let mut new: HashMap<Box<[u16]>, CmpState> = [
            (k("a"), CmpState::Pending),
            (k("b"), CmpState::Pending),
            (k("c"), CmpState::OnlyHere),
            (k("d"), CmpState::Pending),
        ]
        .into_iter()
        .collect();
        carry_states(&mut new, &old);
        assert_eq!(new[&k("a")], CmpState::Same);
        assert_eq!(new[&k("b")], CmpState::Differs);
        assert_eq!(
            new[&k("c")],
            CmpState::OnlyHere,
            "only folder results carry over"
        );
        assert_eq!(new[&k("d")], CmpState::Pending);
    }

    #[test]
    fn compare_steps() {
        let a = WPath::parse(r"C:\a").unwrap();
        let b = WPath::parse(r"D:\b").unwrap();
        let other = WPath::parse(r"D:\other").unwrap();
        let run = (&a, &b);
        assert_eq!(
            compare_step(run, &Shown::Folders(a.clone(), b.clone())),
            CompareStep::Recompute
        );
        assert_eq!(
            compare_step(run, &Shown::Loading),
            CompareStep::Keep,
            "a refresh"
        );
        assert_eq!(
            compare_step(run, &Shown::Folders(a.clone(), other)),
            CompareStep::Off
        );
        assert_eq!(compare_step(run, &Shown::Refused), CompareStep::Off);
    }

    #[test]
    fn nested_folders_are_refused() {
        let p = |s: &str| WPath::parse(s).unwrap();
        assert!(folders_ok(&p(r"C:\a"), &p(r"D:\a")));
        assert!(folders_ok(&p(r"C:\a"), &p(r"C:\ab")));
        assert!(!folders_ok(&p(r"C:\a"), &p(r"C:\A")));
        assert!(!folders_ok(&p(r"C:\a"), &p(r"C:\a\b")));
        assert!(!folders_ok(&p(r"C:\a\b"), &p(r"C:\a")));
    }

    #[test]
    fn compare_colors_and_summary() {
        let pal = crate::theme::DARK;
        assert_eq!(
            cmp_color(Some(CmpState::OnlyHere), &pal),
            Some(pal.cmp_only)
        );
        assert_eq!(cmp_color(Some(CmpState::Newer), &pal), Some(pal.cmp_newer));
        assert_eq!(
            cmp_color(Some(CmpState::Differs), &pal),
            Some(pal.cmp_differs)
        );
        assert_eq!(cmp_color(Some(CmpState::Older), &pal), Some(pal.text_dim));
        assert_eq!(cmp_color(Some(CmpState::Same), &pal), None);
        assert_eq!(cmp_color(None, &pal), None);
        let map: HashMap<Box<[u16]>, CmpState> = [
            ("a", CmpState::OnlyHere),
            ("b", CmpState::OnlyHere),
            ("c", CmpState::Newer),
            ("d", CmpState::Differs),
            ("e", CmpState::Same),
        ]
        .into_iter()
        .map(|(n, s)| (n.encode_utf16().collect::<Vec<u16>>().into_boxed_slice(), s))
        .collect();
        assert_eq!(
            compare_summary(&map),
            "Compare: 2 only here, 1 newer, 1 differ"
        );
        let mut pending = map.clone();
        pending.insert(
            "f".encode_utf16().collect::<Vec<u16>>().into(),
            CmpState::Pending,
        );
        assert!(compare_summary(&pending).ends_with("(comparing folders...)"));
    }

    #[test]
    fn sync_texts() {
        let l = WPath::parse(r"C:\a").unwrap();
        let r = WPath::parse(r"D:\b").unwrap();
        let d = TreeDiff {
            only_left: vec![l.join(&[0x78])],
            newer_left: vec![l.join(&[0x79])],
            only_right: vec![r.join(&[0x7A])],
            differ: vec![l.join(&[0x77])],
            bytes_to_right: 2048,
            bytes_to_left: 10,
            ..TreeDiff::default()
        };
        let q = sync_question(&l, &r, &d);
        assert!(q.contains("To the right: 2 items"), "{q}");
        assert!(q.contains("To the left: 1 item ("), "{q}");
        assert!(
            q.contains("Same time, different size (left alone): 1 item"),
            "{q}"
        );
        assert!(q.ends_with("Nothing is deleted."), "{q}");
        assert_eq!(
            sync_nothing_text(&TreeDiff::default()),
            "The folders are identical."
        );
    }

    #[test]
    fn archive_rename_onto_existing_name_is_a_clash() {
        let loc = ArchiveLoc {
            archive: WPath::parse(r"C:\a.zip").unwrap(),
            inner: "sub".encode_utf16().collect(),
        };
        let ix = sc_core::archive::index::from_raw_for_tests(&[
            ("sub/f.txt", false),
            ("sub/b.txt", false),
            ("sub/d/", true),
        ]);
        let f: Vec<u16> = "f.txt".encode_utf16().collect();
        assert!(archive_rename_clash(&loc, &ix, &f, "b.txt"), "exact name");
        assert!(
            archive_rename_clash(&loc, &ix, &f, "B.TXT"),
            "same name in another case"
        );
        assert!(archive_rename_clash(&loc, &ix, &f, "d"), "a folder");
        assert!(
            !archive_rename_clash(&loc, &ix, &f, "F.TXT"),
            "only its own case changes"
        );
        assert!(!archive_rename_clash(&loc, &ix, &f, "g.txt"));
    }

    #[test]
    fn archive_delete_and_rename_changes() {
        use sc_core::archive::change::Change;
        let loc = ArchiveLoc {
            archive: WPath::parse(r"C:\a.zip").unwrap(),
            inner: "sub".encode_utf16().collect(),
        };
        let ix =
            sc_core::archive::index::from_raw_for_tests(&[("sub/f.txt", false), ("sub/d/", true)]);
        let names: Vec<Vec<u16>> = ["f.txt", "d"]
            .iter()
            .map(|n| n.encode_utf16().collect())
            .collect();
        assert_eq!(
            archive_changes_for_delete(&loc, &names, &ix),
            vec![
                Change::Delete {
                    inner: r"sub\f.txt".into()
                },
                Change::DeleteTree {
                    inner: r"sub\d".into(),
                    keep_special: false
                },
            ]
        );
        assert_eq!(
            rename_change(
                &loc,
                &"f.txt".encode_utf16().collect::<Vec<u16>>(),
                "g.txt",
                false
            ),
            Change::Rename {
                from: r"sub\f.txt".into(),
                to: r"sub\g.txt".into()
            }
        );
        let root = ArchiveLoc {
            inner: Vec::new(),
            ..loc
        };
        assert_eq!(
            rename_change(&root, &"d".encode_utf16().collect::<Vec<u16>>(), "e", true),
            Change::RenameTree {
                from: "d".into(),
                to: "e".into()
            }
        );
    }

    #[test]
    fn passwords_belong_to_the_whole_volume_set() {
        let part = |n: u8| WPath::parse(&format!(r"C:\x\s.part{n}.rar")).unwrap();
        let mut p = Passwords::default();
        p.set(part(2), sc_core::archive::Password::new("pw"));
        assert!(
            p.get(&part(1)).is_some(),
            "the same set, entered from another volume"
        );
        assert!(
            p.prune(&[part(3)]).is_empty(),
            "a tab on another volume still shows it"
        );
        p.forget(&part(1));
        assert!(p.get(&part(2)).is_none());
    }

    #[test]
    fn names_encrypted_tab_saved_as_archive_folder() {
        let loc = ArchiveLoc {
            archive: WPath::parse(r"C:\x\s.rar").unwrap(),
            inner: "sec".encode_utf16().collect(),
        };
        let inside = WPath::parse(r"C:\x\s.rar\sec").unwrap();
        let (path, cursor, keys) = session_path_for(&loc, true, &inside);
        assert_eq!(path, WPath::parse(r"C:\x").unwrap());
        assert_eq!(cursor.as_deref(), Some("s.rar"));
        assert_eq!(keys, None, "no inner name in the session");
        let (path, cursor, keys) = session_path_for(&loc, false, &inside);
        assert_eq!(path, inside);
        assert_eq!(cursor, None);
        assert_eq!(keys, Some((r"C:\x\s.rar".to_string(), "sec".to_string())));
    }

    #[test]
    fn listing_cancel_stops_the_previous_read() {
        let mut lc = ListingCancel::default();
        let first = lc.renew();
        let second = lc.renew();
        assert!(
            first.load(Ordering::SeqCst),
            "a new listing cancels the old one"
        );
        assert!(!second.load(Ordering::SeqCst));
        drop(lc);
        assert!(
            second.load(Ordering::SeqCst),
            "closing the tab cancels it too"
        );
    }
}
