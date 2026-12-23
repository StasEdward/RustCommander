//! One progress window per copy/move job, plus the job's conflict and error dialogs.
//!
//! The progress window is a modeless dialog owned by the main window, so it minimizes with
//! it but never blocks the panels. A 150 ms timer reads `JobHandle::progress()`. Events of
//! the job (`Conflict`, `Error`, `Finished`) reach it through [`on_event`], called by the
//! main window when it drains the job channel.
//!
//! The conflict and error dialogs are modeless too: while one is open the progress window
//! is disabled, which makes the dialog modal to that window only. No nested modal loop runs
//! for them, so several jobs can ask at once and the panels stay usable. The answer is sent
//! to the job the moment a button is pressed.
//!
//! The only nested modal loop is the "Cancel this operation?" box. If the window goes away
//! while that box is open (the app exits), the window's state is kept alive until the box
//! returns and freed there; see `confirm_cancel`.
//!
//! The window has a small layout for work in the background ([`View::Compact`]). It is the same
//! window with fewer controls, so switching does not touch the job. The small window does not
//! keep the focus (see `hand_back`), and its questions open without taking it.
//!
//! State follows the main window's rule: shared references only, `Cell`/`RefCell` inside,
//! no borrow held across a call that can re-enter a window procedure.

use crate::darkmode::DarkMode;
use crate::dialog::{self, BUTTON, DialogColors, EDIT, STATIC, TemplateItem, set_item_text};
use crate::theme::{Theme, rgb};
use crate::util::{center_over, format_filetime, scale, work_area};
use sc_core::copy::{
    ConflictAnswer, ConflictInfo, E_LINK_UNCHECKED, E_SAME_FILE, ErrorAnswer, ErrorInfo, JobEvent,
    JobHandle, JobState, Kind, Progress, Summary,
};
use sc_core::format::group_thousands;
use sc_core::path::WPath;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CreateSolidBrush, DeleteObject, HBRUSH, HDC, HGDIOBJ, MONITOR_DEFAULTTONULL,
    MonitorFromRect, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RedrawWindow,
    SetBkColor, SetTextColor,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Controls::{
    PBM_SETBARCOLOR, PBM_SETBKCOLOR, PBM_SETPOS, PBM_SETRANGE32, PBS_SMOOTH, PROGRESS_CLASSW,
    SetWindowTheme,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetActiveWindow, IsWindowEnabled, SetActiveWindow, SetFocus,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HRESULT, PCWSTR, w};

// Progress window controls.
const ID_FROM_L: i32 = 500;
const ID_FROM: i32 = 501;
const ID_TO_L: i32 = 502;
const ID_TO: i32 = 503;
const ID_FILE_PCT: i32 = 504;
const ID_TOTAL_PCT: i32 = 505;
const ID_STATS: i32 = 506;
const ID_SUMMARY: i32 = 507;
const ID_PAUSE: i32 = 508;
/// "Background", and "Foreground" in the small window.
const ID_BACKGROUND: i32 = 509;
const ID_FILE_BAR: i32 = 510;
const ID_TOTAL_BAR: i32 = 511;
/// Key of the window title in the text cache.
const ID_TITLE: i32 = 0;

// Conflict and error dialog controls.
const ID_Q_HEAD: i32 = 600;
const ID_Q_TLABEL: i32 = 601;
const ID_Q_TPATH: i32 = 602;
const ID_Q_TINFO: i32 = 603;
const ID_Q_SLABEL: i32 = 604;
const ID_Q_SPATH: i32 = 605;
const ID_Q_SINFO: i32 = 606;
const ID_Q_MSG: i32 = 607;
const ID_Q_NOTE: i32 = 608;
const ID_C_OVERWRITE: i32 = 620;
const ID_C_OVERWRITE_ALL: i32 = 621;
const ID_C_OVERWRITE_OLDER: i32 = 622;
const ID_C_RENAME: i32 = 623;
const ID_C_SKIP: i32 = 624;
const ID_C_SKIP_ALL: i32 = 625;
const ID_C_RENAME_ALL: i32 = 626;
const ID_E_RETRY: i32 = 630;
const ID_E_SKIP: i32 = 631;
const ID_E_SKIP_ALL: i32 = 632;
const ID_E_WINDOWS: i32 = 633;

const SS_NOPREFIX: u32 = 0x0080;
const SS_ENDELLIPSIS: u32 = 0x4000;
const SS_PATHELLIPSIS: u32 = 0x8000;
/// `CLR_DEFAULT`: the progress bar's own colors.
const CLR_DEFAULT: isize = 0xFF00_0000;

const TIMER_POLL: usize = 1;
const POLL_MS: u32 = 150;
/// A job that finishes sooner never shows its window (no flash for a quick copy).
const SHOW_DELAY: Duration = Duration::from_millis(300);
/// Speed is the average over this many seconds.
const SPEED_WINDOW: f64 = 3.0;
/// Paths listed per group in the end summary.
const SUMMARY_PATHS: usize = 5;
/// Progress bar range: per mille.
const BAR_RANGE: u64 = 1000;

thread_local! {
    /// Live progress windows (for `is_dialog_message`, `apply_theme` and safe lookups).
    static PROGRESS: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
    /// Live conflict and error dialogs.
    static QUESTIONS: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
}

fn registered(list: &'static std::thread::LocalKey<RefCell<Vec<isize>>>, h: HWND) -> bool {
    let raw = h.0 as isize;
    list.with(|l| l.borrow().contains(&raw))
}

fn register(list: &'static std::thread::LocalKey<RefCell<Vec<isize>>>, h: HWND) {
    list.with(|l| l.borrow_mut().push(h.0 as isize));
}

fn unregister(list: &'static std::thread::LocalKey<RefCell<Vec<isize>>>, h: HWND) {
    let raw = h.0 as isize;
    list.with(|l| l.borrow_mut().retain(|&x| x != raw));
}

// ----- pure helpers --------------------------------------------------------------------

/// Size with one decimal below 100 units: `512 B`, `1.5 KB`, `12.3 MB`, `312 MB`, `1.2 GB`.
pub(crate) fn size_text(n: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if v >= 99.95 {
        format!("{v:.0} {}", UNITS[unit])
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

pub(crate) fn speed_text(bytes_per_sec: f64) -> String {
    format!("{}/s", size_text(bytes_per_sec.max(0.0) as u64))
}

/// `0:06`, `12:34`, `1:02:03`.
pub(crate) fn eta_text(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs % 3600 / 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// `done` of `total` scaled to `0..=range`, rounded down (full only when complete).
fn scaled(done: u64, total: u64, range: u64) -> u64 {
    if total == 0 {
        return 0;
    }
    (u128::from(done.min(total)) * u128::from(range) / u128::from(total)) as u64
}

pub(crate) fn percent(done: u64, total: u64) -> u64 {
    scaled(done, total, 100)
}

fn verb_ing(kind: Kind) -> &'static str {
    match kind {
        Kind::Copy => "Copying",
        Kind::Move => "Moving",
    }
}

fn noun(kind: Kind) -> &'static str {
    match kind {
        Kind::Copy => "Copy",
        Kind::Move => "Move",
    }
}

/// Window title: `Copying 42% — 1.2 GB of 2.9 GB`, `Waiting in queue`, ...
pub(crate) fn title_text(kind: Kind, p: &Progress) -> String {
    let verb = verb_ing(kind);
    match p.state {
        JobState::Queued => "Waiting in queue".to_string(),
        JobState::Scanning => format!("{verb} — scanning"),
        JobState::Running | JobState::Paused => {
            let s = format!(
                "{verb} {}% — {} of {}",
                percent(p.bytes_done, p.bytes_total),
                size_text(p.bytes_done),
                size_text(p.bytes_total)
            );
            if p.state == JobState::Paused {
                format!("{s} (paused)")
            } else {
                s
            }
        }
        JobState::Done => format!("{} finished", noun(kind)),
        JobState::Cancelled => format!("{} cancelled", noun(kind)),
        JobState::Failed => format!("{} failed", noun(kind)),
    }
}

/// Window title once the job is over. Items handed to Windows copy end the job as
/// cancelled, but the work goes on there: the title says so instead of "cancelled".
pub(crate) fn end_title(kind: Kind, p: &Progress, s: &Summary) -> String {
    if s.windows_copy.is_empty() {
        title_text(kind, &with_state(p, s.state))
    } else {
        format!("{} handed to Windows copy", noun(kind))
    }
}

/// Window title in the background, where there is little room: `Copying 42%`.
pub(crate) fn compact_title(kind: Kind, p: &Progress) -> String {
    let paused = match p.state {
        JobState::Running => "",
        JobState::Paused => " (paused)",
        _ => return title_text(kind, p),
    };
    let done = percent(p.bytes_done, p.bytes_total);
    format!("{} {done}%{paused}", verb_ing(kind))
}

/// The line beside the bar in the background: `42% · 312 MB/s`.
pub(crate) fn compact_text(p: &Progress, rate: Option<f64>) -> String {
    let done = percent(p.bytes_done, p.bytes_total);
    match p.state {
        JobState::Queued => "Waiting in queue".to_string(),
        JobState::Scanning => "Scanning...".to_string(),
        JobState::Paused => format!("{done}% · paused"),
        JobState::Running => match rate.filter(|r| *r > 0.0) {
            Some(r) => format!("{done}% · {}", speed_text(r)),
            None => format!("{done}%"),
        },
        _ => format!("{done}%"),
    }
}

/// The line under the bars: `1,204 of 2,880 files · 312 MB/s · 0:06 left`.
pub(crate) fn stats_text(p: &Progress, rate: Option<f64>) -> String {
    match p.state {
        JobState::Queued => "Waiting in queue".to_string(),
        JobState::Scanning if p.files_total > 0 => {
            format!("Scanning: {} files found", group_thousands(p.files_total))
        }
        JobState::Scanning => "Scanning...".to_string(),
        _ => {
            let mut s = format!(
                "{} of {} files",
                group_thousands(p.files_done),
                group_thousands(p.files_total)
            );
            if p.state == JobState::Paused {
                s.push_str(" · paused");
            } else if p.state == JobState::Running
                && let Some(r) = rate.filter(|r| *r > 0.0)
            {
                let left = p.bytes_total.saturating_sub(p.bytes_done) as f64;
                s.push_str(&format!(
                    " · {} · {} left",
                    speed_text(r),
                    eta_text((left / r).ceil() as u64)
                ));
            }
            s
        }
    }
}

/// Moving average of the copy speed over the last [`SPEED_WINDOW`] seconds.
#[derive(Debug, Default)]
pub(crate) struct Speed {
    /// (seconds, bytes done), oldest first.
    samples: VecDeque<(f64, u64)>,
}

impl Speed {
    pub(crate) fn push(&mut self, t: f64, bytes: u64) {
        self.samples.push_back((t, bytes));
        // Keep the newest sample that is at least a window old as the base.
        while self.samples.len() > 2 && t - self.samples[1].0 >= SPEED_WINDOW {
            self.samples.pop_front();
        }
    }

    pub(crate) fn clear(&mut self) {
        self.samples.clear();
    }

    /// Bytes per second, once half a second of samples exists.
    pub(crate) fn rate(&self) -> Option<f64> {
        let (&(t0, b0), &(t1, b1)) = (self.samples.front()?, self.samples.back()?);
        let dt = t1 - t0;
        (dt >= 0.5).then(|| b1.saturating_sub(b0) as f64 / dt)
    }
}

/// Whether the window stays open with a summary when the job is over: when something went
/// another way than the user was told. Files they chose to skip (by an answer, or by
/// "Overwrite all older" meeting targets that are not older) do not keep it: they are in
/// the summary only when it is shown for another reason.
pub(crate) fn needs_summary(s: &Summary) -> bool {
    s.state == JobState::Failed
        || !s.failed.is_empty()
        || !s.links_not_copied.is_empty()
        || !s.kept_in_archive.is_empty()
}

fn plural(n: u64, one: &str, many: &str) -> String {
    format!("{} {}", group_thousands(n), if n == 1 { one } else { many })
}

/// End summary: counts, then the first few paths of each group. Lines end in CRLF (for a
/// multi-line edit). `msg` turns an HRESULT into text.
pub(crate) fn summary_text(kind: Kind, s: &Summary, msg: &dyn Fn(i32) -> String) -> String {
    let past = match kind {
        Kind::Copy => "Copied",
        Kind::Move => "Moved",
    };
    // Folders moved whole were never looked into: they are named as folders, not as the
    // number of files in them.
    let files = match (s.folders_moved, plural(s.files_copied, "file", "files")) {
        (0, files) => files,
        (n, _) if s.files_copied == 0 => plural(n, "folder", "folders"),
        (n, files) => format!("{} and {files}", plural(n, "folder", "folders")),
    };
    let mut out = match s.state {
        JobState::Cancelled if !s.windows_copy.is_empty() => {
            format!("Handed over to Windows copy. {past} {files}.")
        }
        JobState::Cancelled => format!("Cancelled. {past} {files}."),
        JobState::Failed => format!("The operation failed. {past} {files}."),
        _ => format!("{past} {files}."),
    };
    let mut group = |label: &str, lines: Vec<String>| {
        if lines.is_empty() {
            return;
        }
        out.push_str(&format!(
            "\r\n{label}: {}",
            group_thousands(lines.len() as u64)
        ));
        for l in lines.iter().take(SUMMARY_PATHS) {
            out.push_str(&format!("\r\n    {l}"));
        }
        if lines.len() > SUMMARY_PATHS {
            out.push_str(&format!(
                "\r\n    ... and {} more",
                group_thousands((lines.len() - SUMMARY_PATHS) as u64)
            ));
        }
    };
    group("Skipped", s.skipped.iter().map(WPath::to_string).collect());
    group(
        "Failed",
        s.failed
            .iter()
            .map(|(p, hr)| format!("{p} — {}", msg(*hr)))
            .collect(),
    );
    group(
        "Links not copied",
        s.links_not_copied.iter().map(WPath::to_string).collect(),
    );
    group(
        "Left in the archive (special files)",
        s.kept_in_archive.iter().map(WPath::to_string).collect(),
    );
    group(
        "Handed to Windows copy",
        s.windows_copy.iter().map(WPath::to_string).collect(),
    );
    out
}

/// `R H S` letters of the read-only, hidden and system attributes (empty when none).
pub(crate) fn attrs_text(attrs: u32) -> String {
    [(0x1, "R"), (0x2, "H"), (0x4, "S")]
        .iter()
        .filter(|(bit, _)| attrs & bit != 0)
        .map(|(_, l)| *l)
        .collect::<Vec<_>>()
        .join(" ")
}

/// One file's line in the conflict dialog: `1,234 bytes · 2026-12-01 10:00 · R H`.
pub(crate) fn file_line(size: u64, date: &str, extra: &str) -> String {
    [
        plural(size, "byte", "bytes"),
        date.to_string(),
        extra.to_string(),
    ]
    .into_iter()
    .filter(|p| !p.is_empty())
    .collect::<Vec<_>>()
    .join(" · ")
}

/// How the source's time compares with the target's.
pub(crate) fn age_word(src_mtime: u64, dst_mtime: u64) -> &'static str {
    match src_mtime.cmp(&dst_mtime) {
        std::cmp::Ordering::Greater => "newer",
        std::cmp::Ordering::Less => "older",
        std::cmp::Ordering::Equal => "same time",
    }
}

pub(crate) fn conflict_answer(id: i32) -> Option<ConflictAnswer> {
    Some(match id {
        ID_C_OVERWRITE => ConflictAnswer::Overwrite,
        ID_C_OVERWRITE_ALL => ConflictAnswer::OverwriteAll,
        ID_C_OVERWRITE_OLDER => ConflictAnswer::OverwriteAllOlder,
        ID_C_RENAME => ConflictAnswer::Rename,
        ID_C_SKIP => ConflictAnswer::Skip,
        ID_C_SKIP_ALL => ConflictAnswer::SkipAll,
        ID_C_RENAME_ALL => ConflictAnswer::RenameAll,
        _ if id == IDCANCEL.0 => ConflictAnswer::Cancel,
        _ => return None,
    })
}

/// `windows_copy` says whether "Use Windows copy" is offered (otherwise its id is ignored).
pub(crate) fn error_answer(id: i32, windows_copy: bool) -> Option<ErrorAnswer> {
    Some(match id {
        ID_E_RETRY => ErrorAnswer::Retry,
        ID_E_SKIP => ErrorAnswer::Skip,
        ID_E_SKIP_ALL => ErrorAnswer::SkipAll,
        ID_E_WINDOWS if windows_copy => ErrorAnswer::UseWindowsCopy,
        _ if id == IDCANCEL.0 => ErrorAnswer::Cancel,
        _ => return None,
    })
}

/// The conflict question's heading: an encrypted archive entry says what overwriting does.
pub(crate) fn conflict_heading(c: &sc_core::copy::ConflictInfo) -> &'static str {
    if c.dst_encrypted {
        "The target is encrypted in the archive; overwriting saves the new version without a password."
    } else {
        "The target already exists. Overwrite it?"
    }
}

/// Errors whose Retry asks for the archive password first.
pub(crate) fn retry_needs_password(hr: i32) -> bool {
    use sc_core::archive::{E_PASSWORD_REQUIRED, E_WRONG_PASSWORD, E_WRONG_PASSWORD_OR_DAMAGED};
    matches!(
        hr,
        E_PASSWORD_REQUIRED | E_WRONG_PASSWORD | E_WRONG_PASSWORD_OR_DAMAGED
    )
}

/// The text for an error, with the job's detail where it adds something (the name of a
/// missing volume).
pub(crate) fn error_text_with_detail(hr: i32, detail: Option<&str>) -> String {
    match detail {
        Some(name) if hr == sc_core::archive::E_VOLUME_MISSING => format!("Volume missing: {name}"),
        Some(said) if hr == sc_core::copy::E_REMOTE => said.to_string(),
        Some(size) if hr == sc_core::archive::E_MEMORY_LIMIT => {
            format!("Needs more memory than allowed (dictionary of {size})")
        }
        _ => hr_message(hr),
    }
}

fn hr_message(hr: i32) -> String {
    if let Some(text) = sc_core::archive::error_text(hr) {
        return text.to_string();
    }
    // The engine's own codes: the system has no text for them.
    if hr == E_SAME_FILE {
        return "Source and target are the same file".to_string();
    }
    if hr == sc_core::copy::E_REMOTE {
        return "The server refuses, or the connection is lost".to_string();
    }
    if hr == E_LINK_UNCHECKED {
        return "Cannot check where the link points, so the existing file was not replaced"
            .to_string();
    }
    let m = windows::core::Error::from_hresult(HRESULT(hr)).message();
    let m = m.trim_end();
    if m.is_empty() {
        format!("Error 0x{:08X}", hr as u32)
    } else {
        m.to_string()
    }
}

// ----- layouts of the progress window ---------------------------------------------------

/// What the progress window shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    /// Files, both bars, all numbers.
    Full,
    /// In the background: the bar of the whole job and its speed.
    Compact,
    /// The job is over and something went wrong: the list of it.
    Summary,
}

/// Every control of the progress window.
const ALL_ITEMS: [i32; 13] = [
    ID_FROM_L,
    ID_FROM,
    ID_TO_L,
    ID_TO,
    ID_FILE_PCT,
    ID_TOTAL_PCT,
    ID_STATS,
    ID_SUMMARY,
    ID_FILE_BAR,
    ID_TOTAL_BAR,
    ID_BACKGROUND,
    ID_PAUSE,
    IDCANCEL.0,
];

/// Client size of a layout in dialog units.
fn view_size(view: View) -> (i16, i16) {
    match view {
        View::Full | View::Summary => (300, 100),
        View::Compact => (172, 38),
    }
}

/// Where a control is in a layout (x, y, width, height in dialog units); None: not shown.
fn spot(view: View, id: i32) -> Option<[i16; 4]> {
    const CANCEL: i32 = IDCANCEL.0;
    Some(match (view, id) {
        (View::Full, ID_FROM_L) => [7, 8, 22, 9],
        (View::Full, ID_FROM) => [30, 8, 263, 9],
        (View::Full, ID_TO_L) => [7, 20, 22, 9],
        (View::Full, ID_TO) => [30, 20, 263, 9],
        (View::Full, ID_FILE_BAR) => [7, 34, 240, 9],
        (View::Full, ID_FILE_PCT) => [251, 34, 42, 9],
        (View::Full, ID_TOTAL_BAR) => [7, 48, 240, 9],
        (View::Full, ID_TOTAL_PCT) => [251, 48, 42, 9],
        (View::Full, ID_STATS) => [7, 63, 286, 9],
        (View::Full, ID_BACKGROUND) => [135, 79, 50, 14],
        (View::Full, ID_PAUSE) => [189, 79, 50, 14],
        (View::Full | View::Summary, CANCEL) => [243, 79, 50, 14],
        (View::Summary, ID_SUMMARY) => [7, 7, 286, 66],
        (View::Compact, ID_TOTAL_BAR) => [7, 5, 84, 9],
        (View::Compact, ID_STATS) => [95, 5, 72, 9],
        (View::Compact, ID_BACKGROUND) => [7, 19, 50, 14],
        (View::Compact, ID_PAUSE) => [61, 19, 50, 14],
        (View::Compact, CANCEL) => [115, 19, 50, 14],
        _ => return None,
    })
}

/// Where a small window of `size` goes: the bottom right corner of `area`, above the small
/// windows already there (`taken`), then in the next column to the left. When all is full it
/// goes to the corner, over the others.
fn stack_place(size: (i32, i32), taken: &[RECT], area: RECT, gap: i32) -> (i32, i32) {
    let (w, h) = size;
    let corner = (
        (area.right - gap - w).max(area.left),
        (area.bottom - gap - h).max(area.top),
    );
    let (mut x, mut y) = corner;
    while x >= area.left {
        while y >= area.top {
            let free = taken
                .iter()
                .all(|t| x >= t.right || x + w <= t.left || y >= t.bottom || y + h <= t.top);
            if free {
                return (x, y);
            }
            y -= h + gap;
        }
        y = corner.1;
        x -= w + gap;
    }
    corner
}

// ----- progress window -----------------------------------------------------------------

struct State {
    job: JobHandle,
    kind: Kind,
    /// Lives in the main window, which outlives every progress window (they are owned by
    /// it and destroyed with it, before its state is dropped).
    dark: *const DarkMode,
    colors: Cell<DialogColors>,
    bg_brush: Cell<HBRUSH>,
    file_bar: Cell<HWND>,
    total_bar: Cell<HWND>,
    opened: Instant,
    shown: Cell<bool>,
    paused: Cell<bool>,
    speed: RefCell<Speed>,
    view: Cell<View>,
    /// Top left corner of the full window while the small one is shown.
    full_at: Cell<Option<(i32, i32)>>,
    /// Where the user dragged the small window to.
    compact_at: Cell<Option<(i32, i32)>>,
    /// The window that was active before this one or its question; may be gone by now.
    before: Cell<HWND>,
    /// Last text set per control (`ID_TITLE` = the window title), to avoid flicker.
    texts: RefCell<HashMap<i32, String>>,
    bars: Cell<(u64, u64)>,
    /// From/To shown until the job reports its current file.
    route: RefCell<(String, String)>,
    /// The open conflict or error dialog.
    question: Cell<HWND>,
    finished: Cell<bool>,
    /// The user cancelled from this window: close it once the job has finished.
    closing: Cell<bool>,
    /// "Cancel this operation?" is open.
    in_prompt: Cell<bool>,
    /// The window was destroyed while the prompt was open; the prompt frees the state.
    dead: Cell<bool>,
    /// `Finished` that arrived while the prompt was open.
    pending: RefCell<Option<Summary>>,
    /// A question of the job that came while "Cancel this operation?" was open: shown
    /// once that box is answered No (on Yes the job is cancelled, which also ends its wait).
    pending_ask: RefCell<Option<Ask>>,
}

/// The state of a live progress window.
fn progress_ptr(hwnd: HWND) -> Option<*const State> {
    if !registered(&PROGRESS, hwnd) {
        return None;
    }
    // SAFETY: a registered HWND is one of our live progress windows; GWLP_USERDATA holds
    // its State pointer from WM_INITDIALOG until WM_NCDESTROY unregisters it.
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const State;
    (!p.is_null()).then_some(p)
}

fn progress_state<'a>(hwnd: HWND) -> Option<&'a State> {
    // SAFETY: see progress_ptr. Only shared references are made, and none is used after
    // the window is destroyed.
    progress_ptr(hwnd).map(|p| unsafe { &*p })
}

fn colors_of(theme: &Theme) -> DialogColors {
    let p = &theme.palette;
    DialogColors {
        dark: theme.is_dark,
        bg: p.status_bg,
        text: p.text,
        edit_bg: p.panel_bg,
        sel_bg: p.active_bg,
        sel_text: p.active_text,
    }
}

fn progress_template(kind: Kind) -> Vec<u32> {
    let path = SS_NOPREFIX | SS_PATHELLIPSIS;
    let summary = ES_MULTILINE as u32 | ES_READONLY as u32 | ES_AUTOVSCROLL as u32 | WS_VSCROLL.0;
    // The bars are not among the predefined classes: `create_bar` makes them.
    let items: Vec<TemplateItem> = [
        (SS_NOPREFIX, ID_FROM_L, STATIC),
        (path, ID_FROM, STATIC),
        (SS_NOPREFIX, ID_TO_L, STATIC),
        (path, ID_TO, STATIC),
        (SS_NOPREFIX, ID_FILE_PCT, STATIC),
        (SS_NOPREFIX, ID_TOTAL_PCT, STATIC),
        (SS_NOPREFIX | SS_ENDELLIPSIS, ID_STATS, STATIC),
        (summary, ID_SUMMARY, EDIT),
        (WS_TABSTOP.0, ID_BACKGROUND, BUTTON),
        (WS_TABSTOP.0, ID_PAUSE, BUTTON),
        (WS_TABSTOP.0, IDCANCEL.0, BUTTON),
    ]
    .into_iter()
    .map(|(style, id, class)| {
        let rect = spot(View::Full, id).or(spot(View::Summary, id));
        (style, rect.unwrap_or_default(), id, class)
    })
    .collect();
    let mut t = dialog::template(verb_ing(kind), view_size(View::Full), &items);
    // The first DWORD is the dialog style: a progress window can be minimized on its own.
    t[0] |= WS_MINIMIZEBOX.0;
    t
}

/// Opens the progress window of `job`, owned by `owner` and not modal. It shows itself after
/// a short delay (or at once when the job asks a question) without taking the focus.
pub fn open(
    owner: HWND,
    job: JobHandle,
    kind: Kind,
    theme: &Theme,
    dark: &DarkMode,
) -> windows::core::Result<HWND> {
    let st = Box::new(State {
        job,
        kind,
        dark: dark as *const DarkMode,
        colors: Cell::new(colors_of(theme)),
        bg_brush: Cell::new(HBRUSH::default()),
        file_bar: Cell::new(HWND::default()),
        total_bar: Cell::new(HWND::default()),
        opened: Instant::now(),
        shown: Cell::new(false),
        paused: Cell::new(false),
        speed: RefCell::new(Speed::default()),
        view: Cell::new(View::Full),
        full_at: Cell::new(None),
        compact_at: Cell::new(None),
        before: Cell::new(HWND::default()),
        texts: RefCell::new(HashMap::new()),
        bars: Cell::new((u64::MAX, u64::MAX)),
        route: RefCell::new((String::new(), String::new())),
        question: Cell::new(HWND::default()),
        finished: Cell::new(false),
        closing: Cell::new(false),
        in_prompt: Cell::new(false),
        dead: Cell::new(false),
        pending: RefCell::new(None),
        pending_ask: RefCell::new(None),
    });
    let template = progress_template(kind);
    let ptr = Box::into_raw(st);
    // SAFETY: the template is a valid DWORD-aligned DLGTEMPLATE used only during the call;
    // `ptr` is handed to the dialog, which frees it in WM_NCDESTROY.
    let hwnd = unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        CreateDialogIndirectParamW(
            Some(hinstance.into()),
            template.as_ptr() as *const DLGTEMPLATE,
            Some(owner),
            Some(progress_proc),
            LPARAM(ptr as isize),
        )
    }?;
    // If WM_INITDIALOG ran, WM_NCDESTROY frees the state on failure; a failure before that
    // leaks the small State, which only happens when out of resources (as in search.rs).
    if let Some(st) = progress_state(hwnd) {
        apply_colors(hwnd, st, theme, dark);
    }
    let others = PROGRESS.with(|p| p.borrow().len()).saturating_sub(1) as i32;
    // SAFETY: valid HWNDs.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    center_over(hwnd, owner, scale(24, dpi) * (others % 6));
    // SAFETY: valid HWND; the timer dies with the window.
    unsafe {
        SetTimer(Some(hwnd), TIMER_POLL, POLL_MS, None);
    }
    Ok(hwnd)
}

/// From/To shown before the job reports its first file (a queued job shows these).
pub fn set_route(hwnd: HWND, from: &str, to: &str) {
    if let Some(st) = progress_state(hwnd) {
        *st.route.borrow_mut() = (from.to_string(), to.to_string());
        put(hwnd, st, ID_FROM, from);
        put(hwnd, st, ID_TO, to);
    }
}

/// Cancels the job without asking (exit). The window closes once the job has finished.
pub fn cancel(hwnd: HWND) {
    if let Some(st) = progress_state(hwnd) {
        st.closing.set(true);
        st.job.cancel();
    }
}

/// Handles an event of this window's job. A conflict or an error opens a dialog modal to
/// this window only; `Finished` closes the window, or shows a summary if anything was
/// skipped, failed or not copied.
pub fn on_event(hwnd: HWND, ev: JobEvent) {
    let Some(ptr) = progress_ptr(hwnd) else {
        return;
    };
    // SAFETY: see progress_ptr. `st` is not used after `finish`, which may destroy the
    // window (and free the state).
    let st = unsafe { &*ptr };
    let step = on_event_step(st.in_prompt.get(), matches!(ev, JobEvent::Finished(_)));
    match (step, ev) {
        (EventStep::Hold, JobEvent::Finished(summary)) => {
            *st.pending.borrow_mut() = Some(summary);
        }
        (EventStep::Hold, JobEvent::Conflict(info)) => {
            *st.pending_ask.borrow_mut() = Some(Ask::Conflict(info));
        }
        (EventStep::Hold, JobEvent::Error(info)) => {
            *st.pending_ask.borrow_mut() = Some(Ask::Error(info));
        }
        (_, JobEvent::Conflict(info)) => ask(hwnd, st, Ask::Conflict(info)),
        (_, JobEvent::Error(info)) => ask(hwnd, st, Ask::Error(info)),
        (_, JobEvent::Finished(summary)) => finish(hwnd, summary),
    }
}

/// What an event of the job does to its progress window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EventStep {
    /// Kept until "Cancel this operation?" is answered: never a second modal box on top.
    Hold,
    /// A question: shown.
    Ask,
    /// The end: the window closes or shows its summary.
    Finish,
}

fn on_event_step(in_prompt: bool, finished: bool) -> EventStep {
    match (in_prompt, finished) {
        (true, _) => EventStep::Hold,
        (false, false) => EventStep::Ask,
        (false, true) => EventStep::Finish,
    }
}

/// What follows once "Cancel this operation?" is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AfterPrompt {
    /// The window was destroyed meanwhile; its state is left to free.
    Free,
    /// Show the question that was held.
    Ask,
    /// Show the summary that came meanwhile.
    Finish,
    Nothing,
}

/// `dead`: the window was destroyed while the box was up; `cancelled`: the answer was Yes
/// (which also ends the job's wait for an answer, so a held question is dropped).
fn after_cancel_prompt(
    dead: bool,
    cancelled: bool,
    held_question: bool,
    held_summary: bool,
) -> AfterPrompt {
    if dead {
        AfterPrompt::Free
    } else if held_question && !cancelled {
        AfterPrompt::Ask
    } else if held_summary {
        AfterPrompt::Finish
    } else {
        AfterPrompt::Nothing
    }
}

/// Lets the progress windows and their dialogs handle Tab, Enter and Esc. Call from the
/// message loop.
pub fn is_dialog_message(msg: &MSG) -> bool {
    if msg.hwnd.is_invalid() {
        return false;
    }
    // SAFETY: GetAncestor accepts any HWND.
    let root = unsafe { GetAncestor(msg.hwnd, GA_ROOT) };
    if root.is_invalid() || !(registered(&PROGRESS, root) || registered(&QUESTIONS, root)) {
        return false;
    }
    // SAFETY: root is one of our live dialogs; msg is a valid MSG.
    unsafe { IsDialogMessageW(root, msg).as_bool() }
}

/// Re-themes every open progress window (app theme change).
pub fn apply_theme(theme: &Theme, dark: &DarkMode) {
    let all: Vec<isize> = PROGRESS.with(|p| p.borrow().clone());
    for raw in all {
        let hwnd = HWND(raw as _);
        if let Some(st) = progress_state(hwnd) {
            apply_colors(hwnd, st, theme, dark);
        }
    }
}

fn apply_colors(hwnd: HWND, st: &State, theme: &Theme, dark: &DarkMode) {
    let colors = colors_of(theme);
    st.colors.set(colors);
    // SAFETY: CreateSolidBrush has no preconditions; the old brush is no longer handed to
    // any control once replaced (they ask again on their next paint).
    unsafe {
        let old = st.bg_brush.replace(CreateSolidBrush(colors.bg));
        if !old.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(old.0));
        }
    }
    let use_dark = colors.dark && dark.undoc_active();
    // SAFETY: valid child HWNDs; theme names are static strings. Failure keeps the light
    // look, which is the documented fallback.
    unsafe {
        for id in [ID_BACKGROUND, ID_PAUSE, IDCANCEL.0, ID_SUMMARY] {
            let h = dialog::item_hwnd(hwnd, id);
            dark.allow_dark_for_window(h, use_dark);
            let name = if use_dark {
                w!("DarkMode_Explorer")
            } else {
                w!("Explorer")
            };
            let _ = SetWindowTheme(h, name, PCWSTR::null());
        }
        for bar in [st.file_bar.get(), st.total_bar.get()] {
            if bar.is_invalid() {
                continue;
            }
            if colors.dark {
                // No dark progress theme exists: drop visual styles and color it ourselves.
                let _ = SetWindowTheme(bar, w!(""), w!(""));
                SendMessageW(
                    bar,
                    PBM_SETBKCOLOR,
                    Some(WPARAM(0)),
                    Some(LPARAM(theme.palette.panel_bg.0 as isize)),
                );
                SendMessageW(
                    bar,
                    PBM_SETBARCOLOR,
                    Some(WPARAM(0)),
                    Some(LPARAM(rgb(0x3A, 0x96, 0xDD).0 as isize)),
                );
            } else {
                let _ = SetWindowTheme(bar, PCWSTR::null(), PCWSTR::null());
                SendMessageW(
                    bar,
                    PBM_SETBKCOLOR,
                    Some(WPARAM(0)),
                    Some(LPARAM(CLR_DEFAULT)),
                );
                SendMessageW(
                    bar,
                    PBM_SETBARCOLOR,
                    Some(WPARAM(0)),
                    Some(LPARAM(CLR_DEFAULT)),
                );
            }
        }
    }
    dark.apply_to_window(hwnd, colors.dark);
    // SAFETY: valid HWND.
    unsafe {
        let _ = RedrawWindow(
            Some(hwnd),
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN,
        );
    }
}

/// A dialog-unit rectangle in pixels.
fn du_rect(dlg: HWND, rect: [i16; 4]) -> RECT {
    let [x, y, w, h] = rect.map(i32::from);
    let mut rc = RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    // SAFETY: valid dialog HWND and RECT.
    unsafe {
        let _ = MapDialogRect(dlg, &mut rc);
    }
    rc
}

fn create_bar(dlg: HWND, id: i32) -> HWND {
    let rc = du_rect(dlg, spot(View::Full, id).unwrap_or_default());
    // SAFETY: valid parent; the common controls were initialized at startup
    // (ICC_PROGRESS_CLASS). The bar is a child and dies with the dialog.
    unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let bar = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            PROGRESS_CLASSW,
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(PBS_SMOOTH),
            rc.left,
            rc.top,
            rc.right - rc.left,
            rc.bottom - rc.top,
            Some(dlg),
            Some(HMENU(id as usize as *mut _)),
            Some(hinstance.into()),
            None,
        )
        .unwrap_or_default();
        if !bar.is_invalid() {
            SendMessageW(
                bar,
                PBM_SETRANGE32,
                Some(WPARAM(0)),
                // One step more than shown, for set_bar's step back; 1000 of 1001 looks full.
                Some(LPARAM(BAR_RANGE as isize + 1)),
            );
        }
        bar
    }
}

fn init_progress(dlg: HWND, st: &State) {
    set_item_text(dlg, ID_FROM_L, "From:");
    set_item_text(dlg, ID_TO_L, "To:");
    set_item_text(dlg, ID_PAUSE, "Pause");
    set_item_text(dlg, IDCANCEL.0, "Cancel");
    st.file_bar.set(create_bar(dlg, ID_FILE_BAR));
    st.total_bar.set(create_bar(dlg, ID_TOTAL_BAR));
    show_item(dlg, ID_SUMMARY, false);
    let p = st.job.progress();
    update(dlg, st, &p);
}

fn show_item(dlg: HWND, id: i32, on: bool) {
    // SAFETY: valid HWND (or null, which ShowWindow rejects).
    unsafe {
        let _ = ShowWindow(
            dialog::item_hwnd(dlg, id),
            if on { SW_SHOW } else { SW_HIDE },
        );
    }
}

/// Sets a control's text (or the title for `ID_TITLE`) only when it changed.
fn put(dlg: HWND, st: &State, id: i32, text: &str) {
    {
        let mut cache = st.texts.borrow_mut();
        if cache.get(&id).map(String::as_str) == Some(text) {
            return;
        }
        cache.insert(id, text.to_string());
    }
    if id == ID_TITLE {
        let t: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        // SAFETY: valid HWND; NUL-terminated text for the duration of the call.
        unsafe {
            let _ = SetWindowTextW(dlg, PCWSTR(t.as_ptr()));
        }
    } else {
        set_item_text(dlg, id, text);
    }
}

fn set_bar(bar: HWND, pos: u64) {
    // SAFETY: valid HWND (a failed creation leaves it null, which SendMessage ignores).
    unsafe {
        // A themed bar animates only forward moves, so it lags behind the real position:
        // step one past it and back (the range has room for that one extra step).
        SendMessageW(bar, PBM_SETPOS, Some(WPARAM(pos as usize + 1)), None);
        SendMessageW(bar, PBM_SETPOS, Some(WPARAM(pos as usize)), None);
    }
}

fn update(dlg: HWND, st: &State, p: &Progress) {
    let rate = {
        let mut speed = st.speed.borrow_mut();
        if p.state == JobState::Running {
            speed.push(st.opened.elapsed().as_secs_f64(), p.bytes_done);
        } else {
            speed.clear();
        }
        speed.rate()
    };
    let compact = st.view.get() == View::Compact;
    let title = if compact {
        compact_title(st.kind, p)
    } else {
        title_text(st.kind, p)
    };
    put(dlg, st, ID_TITLE, &title);
    let (from, to) = match &p.current {
        Some((s, t)) => (s.to_string(), t.to_string()),
        None => st.route.borrow().clone(),
    };
    put(dlg, st, ID_FROM, &from);
    put(dlg, st, ID_TO, &to);
    let file = scaled(p.file_done, p.file_total, BAR_RANGE);
    let total = scaled(p.bytes_done, p.bytes_total, BAR_RANGE);
    if st.bars.replace((file, total)) != (file, total) {
        set_bar(st.file_bar.get(), file);
        set_bar(st.total_bar.get(), total);
    }
    put(
        dlg,
        st,
        ID_FILE_PCT,
        &format!("file {}%", percent(p.file_done, p.file_total)),
    );
    put(
        dlg,
        st,
        ID_TOTAL_PCT,
        &format!("total {}%", percent(p.bytes_done, p.bytes_total)),
    );
    let stats = if st.closing.get() {
        "Cancelling...".to_string()
    } else if compact {
        compact_text(p, rate)
    } else {
        stats_text(p, rate)
    };
    put(dlg, st, ID_STATS, &stats);
    put(
        dlg,
        st,
        ID_BACKGROUND,
        if compact { "Foreground" } else { "Background" },
    );
    put(
        dlg,
        st,
        ID_PAUSE,
        if st.paused.get() { "Resume" } else { "Pause" },
    );
}

fn show(dlg: HWND, st: &State) {
    st.shown.set(true);
    // SAFETY: valid HWND. Shown without activation: the focus stays in the panel.
    unsafe {
        let _ = ShowWindow(dlg, SW_SHOWNOACTIVATE);
    }
}

fn tick(dlg: HWND, st: &State) {
    if st.finished.get() {
        return;
    }
    if !st.shown.get() && st.opened.elapsed() >= SHOW_DELAY {
        show(dlg, st);
    }
    let p = st.job.progress();
    update(dlg, st, &p);
}

/// Shows the controls of the current view at their places, hides the others.
fn apply_view(dlg: HWND, st: &State) {
    for id in ALL_ITEMS {
        let Some(rect) = spot(st.view.get(), id) else {
            show_item(dlg, id, false);
            continue;
        };
        let rc = du_rect(dlg, rect);
        // SAFETY: valid HWND (or null: the call fails and nothing moves).
        unsafe {
            let _ = SetWindowPos(
                dialog::item_hwnd(dlg, id),
                None,
                rc.left,
                rc.top,
                rc.right - rc.left,
                rc.bottom - rc.top,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }
}

fn window_rect(hwnd: HWND) -> RECT {
    let mut rc = RECT::default();
    // SAFETY: valid out structure; the call fails for a window that is gone.
    unsafe {
        let _ = GetWindowRect(hwnd, &mut rc);
    }
    rc
}

/// The size of the whole window in its current view, at the DPI it has now.
fn outer_size(dlg: HWND, st: &State) -> (i32, i32) {
    let (w, h) = view_size(st.view.get());
    let want = du_rect(dlg, [0, 0, w, h]);
    let outer = window_rect(dlg);
    let mut client = RECT::default();
    // SAFETY: valid HWND and out structure.
    unsafe {
        let _ = GetClientRect(dlg, &mut client);
    }
    (
        want.right + (outer.right - outer.left) - client.right,
        want.bottom + (outer.bottom - outer.top) - client.bottom,
    )
}

/// Whether a window of `size` at `at` is on a monitor.
fn on_screen(at: (i32, i32), size: (i32, i32)) -> bool {
    let rc = RECT {
        left: at.0,
        top: at.1,
        right: at.0 + size.0,
        bottom: at.1 + size.1,
    };
    // SAFETY: a valid RECT for the call.
    unsafe { !MonitorFromRect(&rc, MONITOR_DEFAULTTONULL).is_invalid() }
}

/// The place of the small window: where the user dragged it to, or the bottom right corner
/// of the main window beside the small windows of the other jobs.
fn compact_place(dlg: HWND, st: &State, size: (i32, i32)) -> (i32, i32) {
    if let Some(at) = st.compact_at.get()
        && on_screen(at, size)
    {
        return at;
    }
    let owner = owner_of(dlg);
    let (mut client, mut origin) = (RECT::default(), POINT::default());
    // SAFETY: valid HWNDs and out structures.
    let gap = unsafe {
        let _ = GetClientRect(owner, &mut client);
        let _ = ClientToScreen(owner, &mut origin);
        scale(8, GetDpiForWindow(owner))
    };
    let work = work_area(owner);
    let area = RECT {
        left: origin.x.max(work.left),
        top: origin.y.max(work.top),
        right: (origin.x + client.right).min(work.right),
        bottom: (origin.y + client.bottom).min(work.bottom),
    };
    let others: Vec<isize> = PROGRESS.with(|p| p.borrow().clone());
    let taken: Vec<RECT> = others
        .into_iter()
        .map(|raw| HWND(raw as _))
        .filter(|&h| h != dlg && progress_state(h).is_some_and(|s| s.view.get() == View::Compact))
        .map(window_rect)
        .collect();
    stack_place(size, &taken, area, gap)
}

/// Changes to `view` and gives the window its size and place, without activating it.
fn set_view(dlg: HWND, st: &State, view: View) {
    let old = st.view.replace(view);
    if old == view {
        return;
    }
    if (old == View::Compact) == (view == View::Compact) {
        // Full to summary: the same window with other controls.
        apply_view(dlg, st);
        return;
    }
    // SAFETY: valid HWND. A minimized window has no place to leave from or go to.
    unsafe {
        if IsIconic(dlg).as_bool() {
            let _ = ShowWindow(dlg, SW_SHOWNOACTIVATE);
        }
    }
    if view == View::Compact {
        let rc = window_rect(dlg);
        st.full_at.set(Some((rc.left, rc.top)));
    }
    // Once more when the new place is on a monitor with another DPI: the sizes change there.
    for _ in 0..2 {
        // SAFETY: valid HWND.
        let dpi = unsafe { GetDpiForWindow(dlg) };
        apply_view(dlg, st);
        let size = outer_size(dlg, st);
        let at = if view == View::Compact {
            Some(compact_place(dlg, st, size))
        } else {
            st.full_at.get().filter(|&at| on_screen(at, size))
        };
        let (x, y) = at.unwrap_or_default();
        // SAFETY: valid HWND.
        let same_dpi = unsafe {
            let mut flags = SWP_NOZORDER | SWP_NOACTIVATE;
            if at.is_none() {
                flags |= SWP_NOMOVE; // centered below
            }
            let _ = SetWindowPos(dlg, None, x, y, size.0, size.1, flags);
            GetDpiForWindow(dlg) == dpi
        };
        if at.is_none() {
            center_over(dlg, owner_of(dlg), 0);
        }
        if same_dpi {
            break;
        }
    }
    // SAFETY: valid HWND.
    unsafe {
        let _ = RedrawWindow(
            Some(dlg),
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
        );
    }
}

/// The Background/Foreground button. The job goes on as it is.
fn toggle_background(dlg: HWND, st: &State) {
    let view = match st.view.get() {
        View::Full => View::Compact,
        View::Compact => View::Full,
        View::Summary => return,
    };
    set_view(dlg, st, view);
    let p = st.job.progress();
    update(dlg, st, &p);
    hand_back(dlg, st);
}

fn owner_of(hwnd: HWND) -> HWND {
    // SAFETY: valid HWND.
    unsafe { GetWindow(hwnd, GW_OWNER) }.unwrap_or_default()
}

/// WM_ACTIVATE of the progress window or its question: remembers where the focus came from.
fn note_activation(st: &State, wparam: WPARAM, lparam: LPARAM) {
    let from = HWND(lparam.0 as _);
    // Coming back from "Cancel this operation?" says nothing new.
    if wparam.0 & 0xFFFF == WA_INACTIVE as usize || st.in_prompt.get() {
        return;
    }
    if !registered(&PROGRESS, from) && !registered(&QUESTIONS, from) {
        st.before.set(from); // null when it is a window of another program
    }
}

/// In the background, `hwnd` (the progress window of `st` or its question) gives the
/// activation back to the window that had it before, else to the main window. Nothing
/// happens when `hwnd` is not active.
fn hand_back(hwnd: HWND, st: &State) {
    if st.view.get() != View::Compact {
        return;
    }
    // SAFETY: these calls accept any HWND, also one that is gone. SetActiveWindow only
    // takes windows of this thread, and is not called for others.
    unsafe {
        if GetActiveWindow() != hwnd {
            return;
        }
        let usable = |h: HWND| {
            !h.is_invalid()
                && GetWindowThreadProcessId(h, None) == GetCurrentThreadId()
                && IsWindowVisible(h).as_bool()
                && IsWindowEnabled(h).as_bool()
        };
        let mut main = hwnd;
        while let Ok(owner) = GetWindow(main, GW_OWNER) {
            main = owner;
        }
        if let Some(to) = [st.before.get(), main].into_iter().find(|&h| usable(h)) {
            let _ = SetActiveWindow(to);
        }
    }
}

/// Draws the eye to the question `q` of a job in the background: its title flashes, and the
/// taskbar button of the main window while another program is in front.
fn flash(q: HWND, main: HWND) {
    let info = |hwnd: HWND, flags, count| FLASHWINFO {
        cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
        hwnd,
        dwFlags: flags,
        uCount: count,
        dwTimeout: 0,
    };
    // SAFETY: valid HWNDs; the structures live for the calls.
    unsafe {
        let _ = FlashWindowEx(&info(q, FLASHW_CAPTION, 3));
        if GetWindowThreadProcessId(GetForegroundWindow(), None) != GetCurrentThreadId() {
            let _ = FlashWindowEx(&info(main, FLASHW_TRAY | FLASHW_TIMERNOFG, 0));
        }
    }
}

fn toggle_pause(dlg: HWND, st: &State) {
    if st.finished.get() || st.closing.get() {
        return;
    }
    let paused = !st.paused.get();
    st.paused.set(paused);
    if paused {
        st.job.pause();
    } else {
        st.job.resume();
    }
    let p = st.job.progress();
    update(dlg, st, &p);
}

/// Cancel button, Esc or closing the window. A finished window just closes; a running job
/// is cancelled after "Cancel this operation?".
///
/// # Safety
/// `ptr` is the live state of `dlg`. No caller frame may hold a reference to it as a
/// function argument: when the window is destroyed while the question is open, the state
/// is freed here.
unsafe fn confirm_cancel(dlg: HWND, ptr: *const State) {
    // SAFETY: per the contract; `st` is not used after the state is freed below.
    let st = unsafe { &*ptr };
    if st.finished.get() || st.closing.get() {
        // Finished, or asked a second time while cancelling: close now.
        // SAFETY: valid HWND.
        unsafe {
            let _ = DestroyWindow(dlg);
        }
        return;
    }
    if st.in_prompt.get() {
        return;
    }
    st.in_prompt.set(true);
    let title: Vec<u16> = noun(st.kind).encode_utf16().chain(Some(0)).collect();
    // SAFETY: valid owner HWND; NUL-terminated strings. The box disables only this window.
    let answer = unsafe {
        crate::util::message_box(
            Some(dlg),
            w!("Cancel this operation?"),
            PCWSTR(title.as_ptr()),
            MB_YESNO | MB_ICONQUESTION,
        )
    };
    st.in_prompt.set(false);
    let step = after_cancel_prompt(
        st.dead.get(),
        answer == IDYES,
        st.pending_ask.borrow().is_some(),
        st.pending.borrow().is_some(),
    );
    if step == AfterPrompt::Free {
        // SAFETY: WM_NCDESTROY ran during the box and left the state to us; nothing else
        // can reach it (the window and its registry entry are gone).
        unsafe { free_state(ptr as *mut State) };
        return;
    }
    if answer == IDYES {
        st.closing.set(true);
        st.job.cancel();
        // SAFETY: valid HWND.
        unsafe {
            let _ = EnableWindow(dialog::item_hwnd(dlg, ID_PAUSE), false);
        }
        let p = st.job.progress();
        update(dlg, st, &p);
        // The cancel ends the job's wait for an answer: its question is dropped.
        st.pending_ask.borrow_mut().take();
    }
    match step {
        AfterPrompt::Ask => {
            let question = st.pending_ask.borrow_mut().take();
            if let Some(a) = question {
                ask(dlg, st, a);
            }
        }
        AfterPrompt::Finish => {
            let pending = st.pending.borrow_mut().take();
            if let Some(summary) = pending {
                finish(dlg, summary);
            }
        }
        AfterPrompt::Free | AfterPrompt::Nothing => {}
    }
    // `finish` may have destroyed the window: `st` is not used, the state is looked up.
    if let Some(st) = progress_state(dlg) {
        hand_back(dlg, st);
    }
}

/// Frees a progress window's state.
///
/// # Safety
/// `ptr` came from `Box::into_raw` in `open`, is no longer reachable from the window, and
/// no reference to it is used afterwards.
unsafe fn free_state(ptr: *mut State) {
    // SAFETY: per the contract.
    let st = unsafe { Box::from_raw(ptr) };
    if !st.finished.get() {
        // The window went away with the job still running (the app exits).
        st.job.cancel();
    }
    let b = st.bg_brush.get();
    if !b.is_invalid() {
        // SAFETY: our brush; no control uses it once the window is gone.
        unsafe {
            let _ = DeleteObject(HGDIOBJ(b.0));
        }
    }
}

/// Closes the open conflict or error dialog of `dlg`, if any.
fn close_question(dlg: HWND, st: &State) {
    let q = st.question.replace(HWND::default());
    if !q.is_invalid() {
        hand_back(q, st);
        // SAFETY: valid HWNDs. The owner is enabled first so it gets the activation back.
        unsafe {
            let _ = EnableWindow(dlg, true);
            let _ = DestroyWindow(q);
        }
    }
}

/// The job is over: close the window, or keep it open with a summary.
fn finish(dlg: HWND, summary: Summary) {
    let Some(st) = progress_state(dlg) else {
        return;
    };
    st.finished.set(true);
    // SAFETY: valid HWND.
    unsafe {
        let _ = KillTimer(Some(dlg), TIMER_POLL);
    }
    close_question(dlg, st);
    if st.closing.get() || !needs_summary(&summary) {
        // SAFETY: valid HWND; `st` is not used after this (WM_NCDESTROY frees it).
        unsafe {
            let _ = DestroyWindow(dlg);
        }
        return;
    }
    // Out of the background too: the list needs the room.
    set_view(dlg, st, View::Summary);
    let p = st.job.progress();
    update(dlg, st, &p);
    put(
        dlg,
        st,
        ID_SUMMARY,
        &summary_text(st.kind, &summary, &hr_message),
    );
    put(dlg, st, IDCANCEL.0, "Close");
    // SAFETY: valid HWNDs. The button that had the focus may be hidden now.
    unsafe {
        if GetActiveWindow() == dlg {
            let _ = SetFocus(Some(dialog::item_hwnd(dlg, IDCANCEL.0)));
        }
    }
    put(dlg, st, ID_TITLE, &end_title(st.kind, &p, &summary));
    if !st.shown.get() {
        show(dlg, st);
    }
}

fn with_state(p: &Progress, state: JobState) -> Progress {
    Progress { state, ..p.clone() }
}

unsafe extern "system" fn progress_proc(
    dlg: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    // SAFETY: the arguments go on as Windows gave them. The guard keeps a panic from
    // unwinding into Windows, which would end the process (see `crash`).
    crate::crash::guard(0, || unsafe {
        progress_proc_unguarded(dlg, msg, wparam, lparam)
    })
}

/// The body of `progress_proc`, run under its panic guard.
unsafe fn progress_proc_unguarded(dlg: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        // SAFETY: lparam is the Box<State> pointer from `open`; ownership moves to the
        // dialog and is released in WM_NCDESTROY.
        unsafe {
            SetWindowLongPtrW(dlg, GWLP_USERDATA, lparam.0);
        }
        register(&PROGRESS, dlg);
        if let Some(st) = progress_state(dlg) {
            init_progress(dlg, st);
        }
        return 0; // hidden for now; the focus stays where it is
    }
    if msg == WM_NCDESTROY {
        unregister(&PROGRESS, dlg);
        // SAFETY: we own the State; the pointer is cleared first so nothing can reach it.
        unsafe {
            let p = SetWindowLongPtrW(dlg, GWLP_USERDATA, 0) as *mut State;
            if !p.is_null() {
                if (*p).in_prompt.get() {
                    // confirm_cancel is still inside its message box; it frees the state.
                    (*p).dead.set(true);
                } else {
                    free_state(p);
                }
            }
        }
        return 0;
    }
    let Some(ptr) = progress_ptr(dlg) else {
        return 0;
    };
    // SAFETY: see progress_ptr. `st` is a local (not an argument of any frame), so the
    // state may be freed by confirm_cancel while this frame runs; it is not used after.
    let st = unsafe { &*ptr };
    match msg {
        WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let c = st.colors.get();
            let hdc = HDC(wparam.0 as _);
            // SAFETY: hdc is the control's paint DC for this message.
            unsafe {
                SetTextColor(hdc, c.text);
                SetBkColor(hdc, c.bg);
            }
            st.bg_brush.get().0 as isize
        }
        WM_TIMER if wparam.0 == TIMER_POLL => {
            tick(dlg, st);
            1
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            if id == ID_PAUSE {
                toggle_pause(dlg, st);
                hand_back(dlg, st);
                1
            } else if id == ID_BACKGROUND {
                toggle_background(dlg, st);
                1
            } else if id == IDCANCEL.0 {
                // SAFETY: ptr is live; only locals of this frame refer to it.
                unsafe { confirm_cancel(dlg, ptr) };
                1
            } else {
                0
            }
        }
        WM_ACTIVATE => {
            note_activation(st, wparam, lparam);
            0
        }
        // Dragged by its title, or clicked beside the buttons.
        WM_EXITSIZEMOVE if st.view.get() == View::Compact => {
            let rc = window_rect(dlg);
            st.compact_at.set(Some((rc.left, rc.top)));
            hand_back(dlg, st);
            1
        }
        WM_LBUTTONUP => {
            hand_back(dlg, st);
            1
        }
        WM_CLOSE => {
            // SAFETY: as above.
            unsafe { confirm_cancel(dlg, ptr) };
            1
        }
        _ => 0,
    }
}

// ----- conflict and error dialogs ------------------------------------------------------

enum Ask {
    Conflict(ConflictInfo),
    Error(ErrorInfo),
}

struct QState {
    /// The progress window this dialog is modal to.
    owner: HWND,
    job: JobHandle,
    kind: Kind,
    ask: Ask,
    /// Opened without the focus (the job is in the background): the default button gets it
    /// when the dialog is activated for the first time.
    focus_due: Cell<bool>,
    dark: *const DarkMode,
    colors: DialogColors,
    bg_brush: HBRUSH,
}

fn question_state<'a>(dlg: HWND) -> Option<&'a QState> {
    if !registered(&QUESTIONS, dlg) {
        return None;
    }
    // SAFETY: a registered HWND is one of our live question dialogs; GWLP_USERDATA holds
    // its QState pointer from WM_INITDIALOG until WM_NCDESTROY unregisters it.
    unsafe { (GetWindowLongPtrW(dlg, GWLP_USERDATA) as *const QState).as_ref() }
}

fn conflict_template() -> Vec<u32> {
    let path = SS_NOPREFIX | SS_PATHELLIPSIS;
    let b = |id: i32, x: i16, y: i16, default: bool| -> TemplateItem {
        let style = if default { BS_DEFPUSHBUTTON as u32 } else { 0 };
        (style | WS_TABSTOP.0, [x, y, 70, 14], id, BUTTON)
    };
    let items: Vec<TemplateItem> = vec![
        (SS_NOPREFIX, [7, 7, 292, 9], ID_Q_HEAD, STATIC),
        (SS_NOPREFIX, [7, 22, 34, 9], ID_Q_TLABEL, STATIC),
        (path, [42, 22, 257, 9], ID_Q_TPATH, STATIC),
        (SS_NOPREFIX, [42, 32, 257, 9], ID_Q_TINFO, STATIC),
        (SS_NOPREFIX, [7, 46, 34, 9], ID_Q_SLABEL, STATIC),
        (path, [42, 46, 257, 9], ID_Q_SPATH, STATIC),
        (SS_NOPREFIX, [42, 56, 257, 9], ID_Q_SINFO, STATIC),
        b(ID_C_OVERWRITE, 7, 72, false),
        b(ID_C_OVERWRITE_ALL, 81, 72, false),
        b(ID_C_OVERWRITE_OLDER, 155, 72, false),
        b(ID_C_RENAME, 229, 72, false),
        b(ID_C_SKIP, 7, 90, true),
        b(ID_C_SKIP_ALL, 81, 90, false),
        b(ID_C_RENAME_ALL, 155, 90, false),
        b(IDCANCEL.0, 229, 90, false),
    ];
    dialog::template("File exists", (306, 111), &items)
}

fn error_template() -> Vec<u32> {
    let items: &[TemplateItem] = &[
        (SS_NOPREFIX, [7, 7, 292, 9], ID_Q_HEAD, STATIC),
        (
            SS_NOPREFIX | SS_PATHELLIPSIS,
            [7, 18, 292, 9],
            ID_Q_SPATH,
            STATIC,
        ),
        (SS_NOPREFIX, [7, 31, 292, 18], ID_Q_MSG, STATIC),
        (SS_NOPREFIX, [7, 51, 292, 9], ID_Q_NOTE, STATIC),
        (
            BS_DEFPUSHBUTTON as u32 | WS_TABSTOP.0,
            [7, 66, 52, 14],
            ID_E_RETRY,
            BUTTON,
        ),
        (WS_TABSTOP.0, [63, 66, 52, 14], ID_E_SKIP, BUTTON),
        (WS_TABSTOP.0, [119, 66, 52, 14], ID_E_SKIP_ALL, BUTTON),
        (WS_TABSTOP.0, [175, 66, 68, 14], ID_E_WINDOWS, BUTTON),
        (WS_TABSTOP.0, [247, 66, 52, 14], IDCANCEL.0, BUTTON),
    ];
    dialog::template("Error", (306, 87), items)
}

/// Opens the conflict or error dialog, modal to the progress window `dlg`.
fn ask(dlg: HWND, st: &State, what: Ask) {
    close_question(dlg, st);
    if !st.shown.get() {
        show(dlg, st);
    }
    let quiet = st.view.get() == View::Compact;
    // SAFETY: valid HWND.
    unsafe {
        if IsIconic(dlg).as_bool() {
            let _ = ShowWindow(dlg, if quiet { SW_SHOWNOACTIVATE } else { SW_RESTORE });
        }
    }
    let template = match what {
        Ask::Conflict(_) => conflict_template(),
        Ask::Error(_) => error_template(),
    };
    let colors = st.colors.get();
    let q = Box::new(QState {
        owner: dlg,
        job: st.job.clone(),
        kind: st.kind,
        ask: what,
        focus_due: Cell::new(quiet),
        dark: st.dark,
        colors,
        // SAFETY: CreateSolidBrush has no preconditions; freed in WM_NCDESTROY.
        bg_brush: unsafe { CreateSolidBrush(colors.bg) },
    });
    let ptr = Box::into_raw(q);
    // SAFETY: valid DWORD-aligned template used only during the call; `ptr` is handed to
    // the dialog, which frees it in WM_NCDESTROY.
    let created = unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        CreateDialogIndirectParamW(
            Some(hinstance.into()),
            template.as_ptr() as *const DLGTEMPLATE,
            Some(dlg),
            Some(question_proc),
            LPARAM(ptr as isize),
        )
    };
    match created {
        Ok(q) => {
            st.question.set(q);
            center_over(q, dlg, 0);
            // About to be disabled: it must not keep the keyboard.
            hand_back(dlg, st);
            // SAFETY: valid HWNDs. Disabling the progress window makes the dialog modal
            // to it alone; the main window stays enabled.
            unsafe {
                let _ = EnableWindow(dlg, false);
                if quiet {
                    // A key meant for the panel must not answer the question.
                    let _ = ShowWindow(q, SW_SHOWNOACTIVATE);
                    flash(q, owner_of(dlg));
                } else {
                    let _ = ShowWindow(q, SW_SHOW);
                    let _ = SetForegroundWindow(q);
                }
            }
        }
        // Nobody can answer: stop the job rather than leave it waiting forever.
        Err(_) => st.job.cancel(),
    }
}

/// The button that has the focus first.
fn default_button(what: &Ask) -> i32 {
    match what {
        Ask::Conflict(_) => ID_C_SKIP,
        Ask::Error(_) => ID_E_RETRY,
    }
}

fn init_question(dlg: HWND, st: &QState) {
    let mut buttons: Vec<i32> = vec![IDCANCEL.0];
    set_item_text(dlg, IDCANCEL.0, "Cancel");
    match &st.ask {
        Ask::Conflict(c) => {
            set_item_text(dlg, ID_Q_HEAD, conflict_heading(c));
            set_item_text(dlg, ID_Q_TLABEL, "Target:");
            set_item_text(dlg, ID_Q_TPATH, &c.target.to_string());
            set_item_text(
                dlg,
                ID_Q_TINFO,
                &file_line(
                    c.dst_size,
                    &format_filetime(c.dst_mtime),
                    &attrs_text(c.dst_attrs),
                ),
            );
            set_item_text(dlg, ID_Q_SLABEL, "Source:");
            set_item_text(dlg, ID_Q_SPATH, &c.source.to_string());
            set_item_text(
                dlg,
                ID_Q_SINFO,
                &file_line(
                    c.src_size,
                    &format_filetime(c.src_mtime),
                    age_word(c.src_mtime, c.dst_mtime),
                ),
            );
            for (id, text) in [
                (ID_C_OVERWRITE, "Overwrite"),
                (ID_C_OVERWRITE_ALL, "Overwrite all"),
                (ID_C_OVERWRITE_OLDER, "Overwrite all older"),
                (ID_C_RENAME, "Rename"),
                (ID_C_SKIP, "Skip"),
                (ID_C_SKIP_ALL, "Skip all"),
                (ID_C_RENAME_ALL, "Rename all"),
            ] {
                set_item_text(dlg, id, text);
                buttons.push(id);
            }
        }
        Ask::Error(e) => {
            let verb = match st.kind {
                Kind::Copy => "copying",
                Kind::Move => "moving",
            };
            set_item_text(dlg, ID_Q_HEAD, &format!("Error while {verb}:"));
            set_item_text(dlg, ID_Q_SPATH, &e.path.to_string());
            let mut text = error_text_with_detail(e.hresult, e.detail.as_deref());
            if e.needs_admin {
                text.push_str(" Administrator rights may be needed.");
            }
            set_item_text(dlg, ID_Q_MSG, &text);
            set_item_text(
                dlg,
                ID_Q_NOTE,
                if e.windows_copy_allowed {
                    "Windows will ask its own questions for these items"
                } else {
                    ""
                },
            );
            for (id, text) in [
                (ID_E_RETRY, "Retry"),
                (ID_E_SKIP, "Skip"),
                (ID_E_SKIP_ALL, "Skip all"),
                (ID_E_WINDOWS, "Use Windows copy"),
            ] {
                set_item_text(dlg, id, text);
                buttons.push(id);
            }
            show_item(dlg, ID_E_WINDOWS, e.windows_copy_allowed);
        }
    }
    // SAFETY: the DarkMode lives in the main window, which outlives this dialog (owned by a
    // progress window, which is owned by the main window); the pointer is never null.
    let dark = unsafe { &*st.dark };
    let use_dark = st.colors.dark && dark.undoc_active();
    // SAFETY: valid child HWNDs; static theme names. Failure keeps the light look.
    unsafe {
        for id in buttons {
            let h = dialog::item_hwnd(dlg, id);
            dark.allow_dark_for_window(h, use_dark);
            if use_dark {
                let _ = SetWindowTheme(h, w!("DarkMode_Explorer"), PCWSTR::null());
            }
        }
        if !st.focus_due.get() {
            let _ = SetFocus(Some(dialog::item_hwnd(dlg, default_button(&st.ask))));
        }
    }
    dark.apply_to_window(dlg, st.colors.dark);
}

unsafe extern "system" fn question_proc(
    dlg: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    // SAFETY: the arguments go on as Windows gave them. The guard keeps a panic from
    // unwinding into Windows, which would end the process (see `crash`).
    crate::crash::guard(0, || unsafe {
        question_proc_unguarded(dlg, msg, wparam, lparam)
    })
}

/// The body of `question_proc`, run under its panic guard.
unsafe fn question_proc_unguarded(dlg: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        // SAFETY: lparam is the Box<QState> pointer from `ask`; ownership moves to the
        // dialog and is released in WM_NCDESTROY.
        unsafe {
            SetWindowLongPtrW(dlg, GWLP_USERDATA, lparam.0);
        }
        register(&QUESTIONS, dlg);
        if let Some(st) = question_state(dlg) {
            init_question(dlg, st);
        }
        return 0; // focus set ourselves
    }
    if msg == WM_NCDESTROY {
        unregister(&QUESTIONS, dlg);
        // SAFETY: we own the QState; the pointer is cleared first so nothing can reach it.
        unsafe {
            let p = SetWindowLongPtrW(dlg, GWLP_USERDATA, 0) as *mut QState;
            if !p.is_null() {
                let st = Box::from_raw(p);
                let _ = DeleteObject(HGDIOBJ(st.bg_brush.0));
            }
        }
        return 0;
    }
    let id = match msg {
        WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let Some(st) = question_state(dlg) else {
                return 0;
            };
            let hdc = HDC(wparam.0 as _);
            // SAFETY: hdc is the control's paint DC for this message.
            unsafe {
                SetTextColor(hdc, st.colors.text);
                SetBkColor(hdc, st.colors.bg);
            }
            return st.bg_brush.0 as isize;
        }
        WM_ACTIVATE => {
            let Some(st) = question_state(dlg) else {
                return 0;
            };
            if let Some(p) = progress_state(st.owner) {
                note_activation(p, wparam, lparam);
            }
            if wparam.0 & 0xFFFF == WA_INACTIVE as usize || !st.focus_due.replace(false) {
                return 0;
            }
            // SAFETY: a child of this dialog.
            unsafe {
                let _ = SetFocus(Some(dialog::item_hwnd(dlg, default_button(&st.ask))));
            }
            return 1; // the default would focus the first button
        }
        WM_COMMAND => (wparam.0 & 0xFFFF) as i32,
        // Alt+F4 or the close box: Cancel, like Esc.
        WM_CLOSE => IDCANCEL.0,
        _ => return 0,
    };
    // Send the answer, then close; the state is not touched after DestroyWindow.
    let owner = {
        let Some(st) = question_state(dlg) else {
            return 0;
        };
        let sent = match &st.ask {
            Ask::Conflict(_) => conflict_answer(id).map(|a| st.job.answer_conflict(a)),
            // Retry after a password error asks for the password first (Cancel there: the
            // question stays).
            Ask::Error(e) if id == ID_E_RETRY && retry_needs_password(e.hresult) => {
                let name = e.detail.clone().unwrap_or_default();
                // SAFETY: `dark` points at the main window's DarkMode, which outlives every
                // question dialog.
                let dark = unsafe { &*st.dark };
                let wrong = e.hresult != sc_core::archive::E_PASSWORD_REQUIRED;
                crate::dialog::password(dlg, dark, st.colors, &name, wrong).map(|password| {
                    if let Some(archive) = st.job.password_archive() {
                        crate::archive_temp::hand_over_password(archive.clone(), password.clone());
                    }
                    st.job.answer_error(ErrorAnswer::RetryWith(password))
                })
            }
            Ask::Error(e) => {
                error_answer(id, e.windows_copy_allowed).map(|a| st.job.answer_error(a))
            }
        };
        if sent.is_none() {
            return 0;
        }
        st.owner
    };
    if let Some(p) = progress_state(owner) {
        p.question.set(HWND::default());
        hand_back(dlg, p);
    }
    // SAFETY: valid HWNDs. The owner is enabled first so it gets the activation back.
    unsafe {
        let _ = EnableWindow(owner, true);
        let _ = DestroyWindow(dlg);
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_follows_the_cancel_prompt() {
        use AfterPrompt::*;
        // The window was destroyed while the box was up: only freeing is left.
        assert_eq!(after_cancel_prompt(true, true, true, true), Free);
        // Cancelled: a held question is dropped (the cancel ended the job's wait); a
        // summary that came meanwhile is shown.
        assert_eq!(after_cancel_prompt(false, true, true, false), Nothing);
        assert_eq!(after_cancel_prompt(false, true, false, true), Finish);
        // Not cancelled: the held question comes first.
        assert_eq!(after_cancel_prompt(false, false, true, false), Ask);
        assert_eq!(after_cancel_prompt(false, false, false, true), Finish);
        assert_eq!(after_cancel_prompt(false, false, false, false), Nothing);
    }

    #[test]
    fn events_wait_while_the_cancel_prompt_is_up() {
        assert_eq!(on_event_step(true, false), EventStep::Hold);
        assert_eq!(on_event_step(true, true), EventStep::Hold);
        assert_eq!(on_event_step(false, false), EventStep::Ask);
        assert_eq!(on_event_step(false, true), EventStep::Finish);
    }

    fn wp(s: &str) -> WPath {
        WPath::parse(s).unwrap()
    }

    #[test]
    fn encrypted_target_changes_the_question() {
        let mut c = sc_core::copy::ConflictInfo {
            source: wp(r"C:\s\a.txt"),
            target: wp(r"C:\a.zip\a.txt"),
            src_size: 1,
            src_mtime: 0,
            dst_size: 1,
            dst_mtime: 0,
            dst_attrs: 0,
            dst_encrypted: false,
        };
        assert_eq!(
            conflict_heading(&c),
            "The target already exists. Overwrite it?"
        );
        c.dst_encrypted = true;
        assert!(conflict_heading(&c).contains("without a password"));
    }

    #[test]
    fn password_errors_ask_for_a_password() {
        use sc_core::archive::{
            E_DAMAGED, E_PASSWORD_REQUIRED, E_WRONG_PASSWORD, E_WRONG_PASSWORD_OR_DAMAGED,
        };
        for hr in [
            E_PASSWORD_REQUIRED,
            E_WRONG_PASSWORD,
            E_WRONG_PASSWORD_OR_DAMAGED,
        ] {
            assert!(retry_needs_password(hr));
        }
        assert!(!retry_needs_password(E_DAMAGED));
    }

    #[test]
    fn archive_errors_have_their_texts() {
        use sc_core::archive::{E_DAMAGED, E_VOLUME_MISSING, E_WRONG_PASSWORD};
        assert_eq!(
            error_text_with_detail(E_VOLUME_MISSING, Some("x.part3.rar")),
            "Volume missing: x.part3.rar"
        );
        assert_eq!(
            error_text_with_detail(E_WRONG_PASSWORD, Some("x.rar")),
            "Wrong password"
        );
        assert_eq!(
            error_text_with_detail(E_DAMAGED, None),
            "The archive is damaged"
        );
        assert_eq!(
            error_text_with_detail(sc_core::archive::E_MEMORY_LIMIT, Some("8 GB")),
            "Needs more memory than allowed (dictionary of 8 GB)"
        );
    }

    fn progress(state: JobState) -> Progress {
        Progress {
            state,
            files_done: 1204,
            files_total: 2880,
            bytes_done: 1_288_490_189,  // 1.2 GiB
            bytes_total: 3_113_851_290, // 2.9 GiB
            file_done: 0,
            file_total: 0,
            current: None,
        }
    }

    fn summary(state: JobState) -> Summary {
        Summary {
            state,
            files_copied: 3,
            folders_moved: 0,
            skipped: Vec::new(),
            failed: Vec::new(),
            links_not_copied: Vec::new(),
            kept_in_archive: Vec::new(),
            windows_copy: Vec::new(),
        }
    }

    #[test]
    fn sizes_have_one_decimal_below_100_units() {
        assert_eq!(size_text(0), "0 B");
        assert_eq!(size_text(1023), "1023 B");
        assert_eq!(size_text(1536), "1.5 KB");
        assert_eq!(size_text(12_900_000), "12.3 MB");
        assert_eq!(size_text(312 << 20), "312 MB");
        assert_eq!(size_text(1_288_490_189), "1.2 GB");
        assert_eq!(size_text(3_113_851_290), "2.9 GB");
        assert_eq!(speed_text(312.0 * 1048576.0), "312 MB/s");
        assert_eq!(speed_text(-5.0), "0 B/s");
    }

    #[test]
    fn eta_formats() {
        assert_eq!(eta_text(0), "0:00");
        assert_eq!(eta_text(6), "0:06");
        assert_eq!(eta_text(754), "12:34");
        assert_eq!(eta_text(3723), "1:02:03");
    }

    #[test]
    fn percent_is_full_only_when_complete() {
        assert_eq!(percent(0, 0), 0);
        assert_eq!(percent(999, 1000), 99);
        assert_eq!(percent(1000, 1000), 100);
        assert_eq!(percent(2000, 1000), 100);
        assert_eq!(percent(u64::MAX - 1, u64::MAX), 99);
        assert_eq!(scaled(1, 2, BAR_RANGE), 500);
    }

    #[test]
    fn titles_follow_the_state() {
        let p = progress(JobState::Running);
        assert_eq!(title_text(Kind::Copy, &p), "Copying 41% — 1.2 GB of 2.9 GB");
        assert_eq!(title_text(Kind::Move, &p), "Moving 41% — 1.2 GB of 2.9 GB");
        assert_eq!(
            title_text(Kind::Copy, &progress(JobState::Paused)),
            "Copying 41% — 1.2 GB of 2.9 GB (paused)"
        );
        assert_eq!(
            title_text(Kind::Copy, &progress(JobState::Queued)),
            "Waiting in queue"
        );
        assert_eq!(
            title_text(Kind::Move, &progress(JobState::Scanning)),
            "Moving — scanning"
        );
        assert_eq!(
            title_text(Kind::Copy, &progress(JobState::Done)),
            "Copy finished"
        );
        assert_eq!(
            title_text(Kind::Move, &progress(JobState::Cancelled)),
            "Move cancelled"
        );
    }

    #[test]
    fn background_texts_are_short() {
        let rate = Some(312.0 * 1048576.0);
        let title = |state| compact_title(Kind::Copy, &progress(state));
        assert_eq!(title(JobState::Running), "Copying 41%");
        assert_eq!(title(JobState::Paused), "Copying 41% (paused)");
        assert_eq!(title(JobState::Queued), "Waiting in queue");
        let text = |state, rate| compact_text(&progress(state), rate);
        assert_eq!(text(JobState::Running, rate), "41% · 312 MB/s");
        assert_eq!(text(JobState::Running, None), "41%");
        assert_eq!(text(JobState::Running, Some(0.0)), "41%");
        assert_eq!(text(JobState::Paused, rate), "41% · paused");
        assert_eq!(text(JobState::Queued, None), "Waiting in queue");
        assert_eq!(text(JobState::Scanning, None), "Scanning...");
    }

    #[test]
    fn every_view_fits_its_window() {
        for view in [View::Full, View::Compact, View::Summary] {
            let (w, h) = view_size(view);
            let shown: Vec<[i16; 4]> = ALL_ITEMS.iter().filter_map(|&i| spot(view, i)).collect();
            for (i, a) in shown.iter().enumerate() {
                assert!(a[0] >= 0 && a[1] >= 0, "{view:?} {a:?}");
                assert!(a[0] + a[2] <= w && a[1] + a[3] <= h, "{view:?} {a:?}");
                for b in &shown[i + 1..] {
                    let apart = a[0] + a[2] <= b[0]
                        || b[0] + b[2] <= a[0]
                        || a[1] + a[3] <= b[1]
                        || b[1] + b[3] <= a[1];
                    assert!(apart, "{view:?}: {a:?} over {b:?}");
                }
            }
        }
        // Cancel is always there; in the background so are the bar, the speed and Pause.
        for view in [View::Full, View::Compact, View::Summary] {
            assert!(spot(view, IDCANCEL.0).is_some());
        }
        let compact = ALL_ITEMS
            .iter()
            .filter(|&&i| spot(View::Compact, i).is_some());
        assert_eq!(
            compact.copied().collect::<Vec<_>>(),
            [ID_STATS, ID_TOTAL_BAR, ID_BACKGROUND, ID_PAUSE, IDCANCEL.0]
        );
    }

    #[test]
    fn small_windows_stack_from_the_corner() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 700,
            bottom: 250,
        };
        let size = (300, 100);
        let mut taken = Vec::new();
        for want in [(390, 140), (390, 30), (80, 140), (80, 30), (390, 140)] {
            let (x, y) = stack_place(size, &taken, area, 10);
            assert_eq!((x, y), want);
            taken.push(RECT {
                left: x,
                top: y,
                right: x + size.0,
                bottom: y + size.1,
            });
        }
        // A free place in the middle of the stack is used again.
        taken.truncate(3);
        taken.remove(0);
        assert_eq!(stack_place(size, &taken, area, 10), (390, 140));
        // A main window smaller than the small one: its top left corner stays in sight.
        let tiny = RECT {
            left: 50,
            top: 60,
            right: 100,
            bottom: 90,
        };
        assert_eq!(stack_place(size, &[], tiny, 10), (50, 60));
    }

    #[test]
    fn stats_line() {
        let p = progress(JobState::Running);
        assert_eq!(stats_text(&p, None), "1,204 of 2,880 files");
        let rate = 312.0 * 1048576.0;
        // 1,825,361,101 bytes left at 312 MiB/s: 5.58 s, shown rounded up.
        assert_eq!(
            stats_text(&p, Some(rate)),
            "1,204 of 2,880 files · 312 MB/s · 0:06 left"
        );
        assert_eq!(stats_text(&p, Some(0.0)), "1,204 of 2,880 files");
        assert_eq!(
            stats_text(&progress(JobState::Paused), Some(rate)),
            "1,204 of 2,880 files · paused"
        );
        assert_eq!(
            stats_text(&progress(JobState::Queued), None),
            "Waiting in queue"
        );
    }

    #[test]
    fn speed_is_a_three_second_moving_average() {
        let mut s = Speed::default();
        assert_eq!(s.rate(), None);
        s.push(0.0, 0);
        s.push(0.15, 15);
        assert_eq!(s.rate(), None, "too short to tell");
        // 100 bytes/s for 10 s, sampled every 150 ms.
        for i in 2..=66 {
            let t = i as f64 * 0.15;
            s.push(t, (t * 100.0) as u64);
        }
        let r = s.rate().unwrap();
        assert!((r - 100.0).abs() < 1.0, "{r}");
        assert!(s.samples.len() <= 22, "window grew to {}", s.samples.len());
        let span = s.samples.back().unwrap().0 - s.samples.front().unwrap().0;
        assert!((3.0..3.2).contains(&span), "span {span}");
        // A stall: after three seconds without progress the speed is zero.
        let (t0, b) = *s.samples.back().unwrap();
        for i in 1..=21 {
            s.push(t0 + i as f64 * 0.15, b);
        }
        assert_eq!(s.rate(), Some(0.0));
        // A jump to 1,000 bytes/s shows within the window, not averaged with old history.
        let (t0, b0) = *s.samples.back().unwrap();
        for i in 1..=21 {
            s.push(t0 + i as f64 * 0.15, b0 + i * 150);
        }
        let r = s.rate().unwrap();
        assert!((r - 1000.0).abs() < 60.0, "{r}");
        s.clear();
        assert_eq!(s.rate(), None);
    }

    #[test]
    fn summary_only_when_something_was_left_out() {
        assert!(!needs_summary(&summary(JobState::Done)));
        assert!(!needs_summary(&summary(JobState::Cancelled)));
        let mut s = summary(JobState::Done);
        s.windows_copy.push(wp(r"C:\a"));
        assert!(!needs_summary(&s), "Windows copy alone closes the window");
        assert!(needs_summary(&summary(JobState::Failed)));
        // What the user chose to skip (a conflict answered with Skip, "Overwrite all older"
        // meeting targets that are not older) they know of: it does not keep the window.
        let mut s = summary(JobState::Done);
        s.skipped.push(wp(r"C:\a"));
        assert!(!needs_summary(&s), "skipped by the user's own answer alone");
        for f in [
            |s: &mut Summary| s.failed.push((wp(r"C:\a"), 5)),
            |s: &mut Summary| s.links_not_copied.push(wp(r"C:\a")),
            |s: &mut Summary| s.kept_in_archive.push(wp(r"C:\a")),
        ] {
            let mut s = summary(JobState::Done);
            f(&mut s);
            assert!(needs_summary(&s));
        }
    }

    #[test]
    fn summary_lists_the_first_paths() {
        let mut s = summary(JobState::Done);
        for i in 0..7 {
            s.skipped.push(wp(&format!(r"C:\d\s{i}.txt")));
        }
        s.failed.push((wp(r"C:\d\f.txt"), 0x8007_0005u32 as i32));
        s.links_not_copied.push(wp(r"C:\d\link"));
        s.kept_in_archive.push(wp(r"C:\a.tar\d\fifo"));
        let text = summary_text(Kind::Move, &s, &|hr| format!("hr {:X}", hr as u32));
        let lines: Vec<&str> = text.split("\r\n").collect();
        assert_eq!(lines[0], "Moved 3 files.");
        assert_eq!(lines[1], "Skipped: 7");
        assert_eq!(lines[2], r"    C:\d\s0.txt");
        assert_eq!(lines[6], r"    C:\d\s4.txt");
        assert_eq!(lines[7], "    ... and 2 more");
        assert_eq!(lines[8], "Failed: 1");
        assert_eq!(lines[9], r"    C:\d\f.txt — hr 80070005");
        assert_eq!(lines[10], "Links not copied: 1");
        assert_eq!(lines[11], r"    C:\d\link");
        assert_eq!(lines[12], "Left in the archive (special files): 1");
        assert_eq!(lines[13], r"    C:\a.tar\d\fifo");
        assert_eq!(lines.len(), 14);
        let mut one = summary(JobState::Cancelled);
        one.files_copied = 1;
        assert_eq!(
            summary_text(Kind::Copy, &one, &|_| String::new()),
            "Cancelled. Copied 1 file."
        );
    }

    #[test]
    fn folders_moved_whole_are_named_as_folders() {
        let text = |folders, files| {
            let mut s = summary(JobState::Done);
            (s.folders_moved, s.files_copied) = (folders, files);
            summary_text(Kind::Move, &s, &|_| String::new())
        };
        assert_eq!(text(0, 3), "Moved 3 files.");
        assert_eq!(text(1, 0), "Moved 1 folder.");
        assert_eq!(text(2, 5), "Moved 2 folders and 5 files.");
        assert_eq!(text(1234, 1), "Moved 1,234 folders and 1 file.");
    }

    #[test]
    fn windows_copy_is_not_called_cancelled() {
        let mut s = summary(JobState::Cancelled);
        s.files_copied = 1;
        s.windows_copy.push(wp(r"C:\d\big"));
        s.failed.push((wp(r"C:\d\link"), 5));
        let text = summary_text(Kind::Move, &s, &|_| "denied".to_string());
        let lines: Vec<&str> = text.split("\r\n").collect();
        assert_eq!(lines[0], "Handed over to Windows copy. Moved 1 file.");
        assert_eq!(lines[3], "Handed to Windows copy: 1");
        let p = progress(JobState::Running);
        assert_eq!(end_title(Kind::Move, &p, &s), "Move handed to Windows copy");
        assert_eq!(
            end_title(Kind::Copy, &p, &summary(JobState::Cancelled)),
            "Copy cancelled"
        );
        assert_eq!(
            end_title(Kind::Copy, &p, &summary(JobState::Done)),
            "Copy finished"
        );
    }

    #[test]
    fn same_file_has_its_own_text() {
        assert_eq!(
            hr_message(E_SAME_FILE),
            "Source and target are the same file"
        );
        assert!(hr_message(E_LINK_UNCHECKED).starts_with("Cannot check where the link points"));
        let exists = hr_message(0x8007_0050u32 as i32);
        assert!(!exists.is_empty() && exists != hr_message(E_SAME_FILE));
    }

    #[test]
    fn conflict_lines() {
        assert_eq!(attrs_text(0x20), "");
        assert_eq!(attrs_text(0x1 | 0x2 | 0x4 | 0x20), "R H S");
        assert_eq!(attrs_text(0x2), "H");
        assert_eq!(
            file_line(1234, "2026-12-01 10:00", "R H"),
            "1,234 bytes · 2026-12-01 10:00 · R H"
        );
        assert_eq!(file_line(1, "", ""), "1 byte");
        assert_eq!(age_word(2, 1), "newer");
        assert_eq!(age_word(1, 2), "older");
        assert_eq!(age_word(1, 1), "same time");
    }

    #[test]
    fn button_ids_map_to_answers() {
        assert_eq!(
            conflict_answer(ID_C_OVERWRITE_OLDER),
            Some(ConflictAnswer::OverwriteAllOlder)
        );
        assert_eq!(
            conflict_answer(ID_C_SKIP_ALL),
            Some(ConflictAnswer::SkipAll)
        );
        assert_eq!(conflict_answer(IDCANCEL.0), Some(ConflictAnswer::Cancel));
        assert_eq!(conflict_answer(ID_Q_HEAD), None);
        assert_eq!(error_answer(ID_E_RETRY, false), Some(ErrorAnswer::Retry));
        assert_eq!(error_answer(ID_E_WINDOWS, false), None);
        assert_eq!(
            error_answer(ID_E_WINDOWS, true),
            Some(ErrorAnswer::UseWindowsCopy)
        );
        assert_eq!(error_answer(IDCANCEL.0, true), Some(ErrorAnswer::Cancel));
    }
}
