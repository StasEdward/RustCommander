//! Typed application settings stored in the INI file.
//!
//! The command line history is stored in the file as plain text, like the rest of the
//! settings: anything typed there (a password passed as an argument, for example) can be
//! read by whoever can read the file, which lives in the user's profile or next to a
//! portable exe. At most [`MAX_CMD_HISTORY`] lines are kept, each at most
//! [`MAX_CMD_LINE`] UTF-16 units long; longer lines are not stored at all.
//!
//! Values read from the file are not trusted: counts, the saved first visible row and the
//! window frame are bounded, and anything out of range falls back to its default.

use crate::buttonbar::{self, BarButton};
use crate::command::MAX_CMD_HISTORY;
use crate::hotkeys::Hotkeys;
use crate::ini::Ini;
use crate::remote::{self, Server};
use crate::sort::SortSpec;
use crate::update::{UpdateSettings, Version};
use std::io;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    /// Follow the Windows "app mode" setting.
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ThemeMode::System => "system",
            ThemeMode::Light => "light",
            ThemeMode::Dark => "dark",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "system" => Some(ThemeMode::System),
            "light" => Some(ThemeMode::Light),
            "dark" => Some(ThemeMode::Dark),
            _ => None,
        }
    }
}

/// A font the user chose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontSpec {
    pub name: String,
    /// In points.
    pub size: u32,
    pub bold: bool,
    pub italic: bool,
}

impl FontSpec {
    /// Windows keeps a font's name in 32 UTF-16 units, the terminator included.
    const MAX_NAME: usize = 31;
    /// Sizes that leave the lists usable.
    pub const SIZES: std::ops::RangeInclusive<u32> = 6..=72;

    /// `Segoe UI,11` or `Cascadia Mono,10,bold,italic`; None for anything else. Read from
    /// the end: a comma may be part of the name.
    pub fn parse(text: &str) -> Option<FontSpec> {
        let (mut bold, mut italic) = (false, false);
        let mut rest = text;
        loop {
            let (before, last) = rest.rsplit_once(',')?;
            let last = last.trim();
            if last.eq_ignore_ascii_case("bold") {
                bold = true;
            } else if last.eq_ignore_ascii_case("italic") {
                italic = true;
            } else {
                let size = last.parse().ok()?;
                let name = before.trim();
                let usable = !name.is_empty()
                    && name.encode_utf16().count() <= Self::MAX_NAME
                    && Self::SIZES.contains(&size);
                return usable.then(|| FontSpec {
                    name: name.to_string(),
                    size,
                    bold,
                    italic,
                });
            }
            rest = before;
        }
    }

    pub fn to_ini(&self) -> String {
        let bold = if self.bold { ",bold" } else { "" };
        let italic = if self.italic { ",italic" } else { "" };
        format!("{},{}{bold}{italic}", self.name, self.size)
    }
}

/// The fonts the user chose; None: the default.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fonts {
    /// The file lists.
    pub list: Option<FontSpec>,
    /// The viewer, the file compare window and the consoles.
    pub mono: Option<FontSpec>,
}

/// The colors of a theme by their names in the file, in the order of the palette.
pub const COLOR_NAMES: [&str; 23] = [
    "WindowBg",
    "PanelBg",
    "Splitter",
    "StatusBg",
    "Text",
    "TextDim",
    "ListBg",
    "ListText",
    "Marked",
    "HiddenMark",
    "ActiveBg",
    "ActiveText",
    "CmpOnly",
    "CmpNewer",
    "CmpDiffers",
    "DiffRemoved",
    "DiffAdded",
    "DiffChanged",
    "DiffGap",
    "ScrollTrack",
    "ScrollThumb",
    "ScrollThumbHot",
    "ScrollThumbPressed",
];

/// Colors set for one theme: names of [`COLOR_NAMES`], in that order, with 0xRRGGBB.
pub type ColorSet = Vec<(&'static str, u32)>;

/// The colors the user set, for each theme; what is not here is the built-in one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Colors {
    pub light: ColorSet,
    pub dark: ColorSet,
}

impl Colors {
    pub fn of(&self, dark: bool) -> &ColorSet {
        if dark { &self.dark } else { &self.light }
    }

    pub fn of_mut(&mut self, dark: bool) -> &mut ColorSet {
        if dark {
            &mut self.dark
        } else {
            &mut self.light
        }
    }
}

/// `#101418` as 0x101418.
pub fn parse_color(text: &str) -> Option<u32> {
    let digits = text.trim().strip_prefix('#')?;
    // from_str_radix alone would take a sign.
    let hex = digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit());
    hex.then(|| u32::from_str_radix(digits, 16).ok()).flatten()
}

/// 0x101418 as `#101418`.
pub fn color_text(rgb: u32) -> String {
    format!("#{rgb:06X}")
}

/// Sets the color `name` in `set`; a name that is not one of [`COLOR_NAMES`] is ignored.
pub fn set_color(set: &mut ColorSet, name: &str, rgb: u32) {
    let place = |name: &str| COLOR_NAMES.iter().position(|n| *n == name);
    let Some(at) = place(name) else {
        return;
    };
    match set.binary_search_by_key(&Some(at), |c| place(c.0)) {
        Ok(i) => set[i].1 = rgb,
        Err(i) => set.insert(i, (COLOR_NAMES[at], rgb)),
    }
}

fn read_colors(ini: &Ini, section: &str) -> ColorSet {
    COLOR_NAMES
        .iter()
        .filter_map(|&name| Some((name, parse_color(ini.get(section, name)?)?)))
        .collect()
}

/// The fonts and colors that are set. A section with nothing in it is not in the file.
fn write_look(ini: &mut Ini, fonts: &Fonts, colors: &Colors) {
    for section in [SEC_FONTS, SEC_COLORS_LIGHT, SEC_COLORS_DARK] {
        ini.remove_section(section);
    }
    for (key, font) in [(KEY_FONT_LIST, &fonts.list), (KEY_FONT_MONO, &fonts.mono)] {
        if let Some(font) = font {
            ini.set(SEC_FONTS, key, &font.to_ini());
        }
    }
    for (section, set) in [
        (SEC_COLORS_LIGHT, &colors.light),
        (SEC_COLORS_DARK, &colors.dark),
    ] {
        for (name, rgb) in set {
            ini.set(section, name, &color_text(*rgb));
        }
    }
}

/// One saved tab: what to show again after a restart.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TabSession {
    pub path: String,
    pub sort: SortSpec,
    /// First visible row.
    pub top: usize,
    /// Name of the entry under the cursor (empty: none).
    pub cursor: String,
    /// Inside an archive: (archive file, path inside it). `path` is then the display path.
    pub archive: Option<(String, String)>,
}

/// Tabs of one panel.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PanelSession {
    pub tabs: Vec<TabSession>,
    pub active: usize,
}

/// Position of the main window or the viewer: the normal (restored) frame in screen pixels, and whether the
/// window was maximized. Restoring a maximized window returns it to this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowPlacement {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub maximized: bool,
}

/// Saved frames outside these bounds are treated as corrupt and ignored.
const MIN_WINDOW_EXTENT: i32 = 100;
const MAX_WINDOW_EXTENT: i32 = 100_000;
const MAX_WINDOW_COORD: i32 = 1_000_000;

impl WindowPlacement {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }

    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }

    fn is_sane(&self) -> bool {
        let extent = MIN_WINDOW_EXTENT..=MAX_WINDOW_EXTENT;
        [self.left, self.top, self.right, self.bottom]
            .iter()
            .all(|c| c.abs() <= MAX_WINDOW_COORD)
            && extent.contains(&self.width())
            && extent.contains(&self.height())
    }

    /// The frame moved, and shrunk if it does not fit, so that it lies entirely inside
    /// `work` = (left, top, right, bottom), e.g. a monitor's work area. Used at start-up so
    /// a window saved on a monitor that is gone (or a smaller one) stays reachable.
    pub fn fit_into(self, work: (i32, i32, i32, i32)) -> Self {
        let (wl, wt, wr, wb) = work;
        if wr <= wl || wb <= wt {
            return self;
        }
        let w = self.width().clamp(1, wr - wl);
        let h = self.height().clamp(1, wb - wt);
        let left = self.left.clamp(wl, wr - w);
        let top = self.top.clamp(wt, wb - h);
        Self {
            left,
            top,
            right: left + w,
            bottom: top + h,
            maximized: self.maximized,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub theme_mode: ThemeMode,
    /// Allows undocumented uxtheme exports (dark menus, dark scrollbars).
    /// Turning it off must leave the app fully working, only lighter in places.
    pub undocumented_dark_mode: bool,
    /// Last directory of the left/right panel. Empty means "use the default".
    pub left_path: String,
    pub right_path: String,
    /// Saved tabs; empty means "one tab with left_path/right_path".
    pub left_tabs: PanelSession,
    pub right_tabs: PanelSession,
    /// External editor for F4 (program name or full path; the file is passed quoted).
    pub editor: String,
    /// Full path of adb.exe for the `adb` button; empty: found on the PATH or in the
    /// Android SDK.
    pub adb: String,
    /// Command line history, most recent first.
    pub cmd_history: Vec<String>,
    /// F5/F6 target history, most recent first, at most [`MAX_COPY_HISTORY`] entries.
    pub copy_history: Vec<String>,
    /// Show entries with the hidden attribute.
    pub show_hidden: bool,
    /// Show entries with the system attribute. An entry with both attributes needs both.
    pub show_system: bool,
    /// Folders customized with a `desktop.ini` (Documents, Downloads, Fonts...) get the
    /// icon Explorer gives them instead of the plain folder: on local drives only.
    pub special_folder_icons: bool,
    /// The panels show a file's extension directly after its name ("report.pdf" in the
    /// Name column) instead of apart in the Ext column, which is then hidden.
    pub ext_after_name: bool,
    /// Buttons of the button bar, and whether it is shown.
    pub buttons: Vec<BarButton>,
    pub show_button_bar: bool,
    /// SSH servers the user added (those of `~/.ssh/config` are not among them).
    pub servers: Vec<Server>,
    /// Last main window position; None: let Windows place it (first start, corrupt values).
    pub window: Option<WindowPlacement>,
    /// The same of the viewer (F3).
    pub viewer: Option<WindowPlacement>,
    /// Looking for new releases (`[Update]`).
    pub update: UpdateSettings,
    /// Fonts and theme colors the user chose (`[Fonts]`, `[Colors.Light]`, `[Colors.Dark]`).
    pub fonts: Fonts,
    pub colors: Colors,
    /// The keys the user changed (`[Hotkeys]`).
    pub hotkeys: Hotkeys,
}

/// The value of the editor setting that means the editor of the program itself.
pub const BUILTIN_EDITOR: &str = "builtin";

/// Default F4 editor: the one of the program.
pub const DEFAULT_EDITOR: &str = BUILTIN_EDITOR;

/// The editor that does not need a program of the system: used where the built-in one
/// cannot take a file (binary, very large).
pub const FALLBACK_EDITOR: &str = "notepad.exe";

/// The setting names the built-in editor.
pub fn is_builtin_editor(editor: &str) -> bool {
    editor.trim().eq_ignore_ascii_case(BUILTIN_EDITOR)
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme_mode: ThemeMode::System,
            undocumented_dark_mode: true,
            left_path: String::new(),
            right_path: String::new(),
            left_tabs: PanelSession::default(),
            right_tabs: PanelSession::default(),
            editor: DEFAULT_EDITOR.to_string(),
            adb: String::new(),
            cmd_history: Vec::new(),
            copy_history: Vec::new(),
            show_hidden: true,
            show_system: true,
            special_folder_icons: true,
            ext_after_name: false,
            buttons: Vec::new(),
            show_button_bar: true,
            servers: Vec::new(),
            window: None,
            viewer: None,
            update: UpdateSettings::default(),
            fonts: Fonts::default(),
            colors: Colors::default(),
            hotkeys: Hotkeys::default(),
        }
    }
}

const SEC_THEME: &str = "Theme";
const KEY_MODE: &str = "Mode";
const KEY_UNDOC: &str = "UndocumentedDarkMode";
const SEC_FONTS: &str = "Fonts";
const KEY_FONT_LIST: &str = "List";
const KEY_FONT_MONO: &str = "Mono";
const SEC_COLORS_LIGHT: &str = "Colors.Light";
const SEC_COLORS_DARK: &str = "Colors.Dark";
const SEC_PANELS: &str = "Panels";
const KEY_LEFT: &str = "LeftPath";
const KEY_RIGHT: &str = "RightPath";
const KEY_SHOW_HIDDEN: &str = "ShowHidden";
const KEY_SHOW_SYSTEM: &str = "ShowSystem";
const KEY_SPECIAL_ICONS: &str = "SpecialFolderIcons";
const KEY_EXT_AFTER_NAME: &str = "ExtAfterName";
const SEC_TOOLS: &str = "Tools";
const KEY_EDITOR: &str = "Editor";
const KEY_ADB: &str = "Adb";
const SEC_CMD_HISTORY: &str = "CommandHistory";
const SEC_COPY_HISTORY: &str = "CopyHistory";
const SEC_WINDOW: &str = "Window";
const SEC_VIEWER: &str = "Viewer";
const SEC_UPDATE: &str = "Update";
const KEY_CHECK_AT_STARTUP: &str = "CheckAtStartup";
const KEY_LAST_CHECK: &str = "LastCheck";
const KEY_DISMISSED: &str = "Dismissed";
const KEY_FOUND: &str = "Found";
const SEC_LEFT_TABS: &str = "LeftTabs";
const SEC_RIGHT_TABS: &str = "RightTabs";
/// Upper bound when reading, so a corrupt Count cannot make us allocate wildly.
const MAX_TABS: usize = 200;
/// Largest saved first-visible row taken from the file; a larger value is treated as
/// corrupt and read as 0. Far more rows than a panel lists in practice, and small enough
/// that scrolling arithmetic (rows times row height, in pixels) cannot overflow.
pub const MAX_TAB_TOP: usize = 10_000_000;
/// Longest command line kept in the history, in UTF-16 units: what cmd.exe accepts.
pub const MAX_CMD_LINE: usize = 8191;

fn read_panel_session(ini: &Ini, sec: &str) -> PanelSession {
    let count = ini
        .get(sec, "Count")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0)
        .min(MAX_TABS);
    let tabs: Vec<TabSession> = (0..count)
        .filter_map(|i| {
            let path = ini.get(sec, &format!("Tab{i}"))?.to_string();
            if path.is_empty() {
                return None;
            }
            Some(TabSession {
                path,
                sort: ini
                    .get(sec, &format!("Tab{i}Sort"))
                    .and_then(SortSpec::parse_setting)
                    .unwrap_or_default(),
                top: ini
                    .get(sec, &format!("Tab{i}Top"))
                    .and_then(|v| v.trim().parse().ok())
                    .filter(|&t| t <= MAX_TAB_TOP)
                    .unwrap_or(0),
                cursor: ini
                    .get(sec, &format!("Tab{i}Cursor"))
                    .unwrap_or_default()
                    .to_string(),
                archive: ini
                    .get(sec, &format!("Tab{i}Archive"))
                    .filter(|a| !a.is_empty())
                    .map(|a| {
                        let inner = ini.get(sec, &format!("Tab{i}Inner")).unwrap_or_default();
                        (a.to_string(), inner.to_string())
                    }),
            })
        })
        .collect();
    let active = ini
        .get(sec, "Active")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0)
        .min(tabs.len().saturating_sub(1));
    PanelSession { tabs, active }
}

fn read_update(ini: &Ini) -> UpdateSettings {
    let d = UpdateSettings::default();
    UpdateSettings {
        check_at_startup: ini
            .get(SEC_UPDATE, KEY_CHECK_AT_STARTUP)
            .and_then(parse_bool)
            .unwrap_or(d.check_at_startup),
        last_check: ini
            .get(SEC_UPDATE, KEY_LAST_CHECK)
            .and_then(|v| v.trim().parse::<u64>().ok()),
        dismissed: ini
            .get(SEC_UPDATE, KEY_DISMISSED)
            .and_then(|v| Version::parse(v.trim())),
        found: ini
            .get(SEC_UPDATE, KEY_FOUND)
            .and_then(|v| Version::parse(v.trim())),
    }
}

fn write_update(ini: &mut Ini, u: &UpdateSettings) {
    let on = if u.check_at_startup { "1" } else { "0" };
    ini.set(SEC_UPDATE, KEY_CHECK_AT_STARTUP, on);
    let last = u.last_check.map(|t| t.to_string()).unwrap_or_default();
    ini.set(SEC_UPDATE, KEY_LAST_CHECK, &last);
    let dismissed = u.dismissed.map(|v| v.tag()).unwrap_or_default();
    ini.set(SEC_UPDATE, KEY_DISMISSED, &dismissed);
    let found = u.found.map(|v| v.tag()).unwrap_or_default();
    ini.set(SEC_UPDATE, KEY_FOUND, &found);
}

fn read_window(ini: &Ini, section: &str) -> Option<WindowPlacement> {
    let num = |key: &str| ini.get(section, key)?.trim().parse::<i32>().ok();
    let p = WindowPlacement {
        left: num("Left")?,
        top: num("Top")?,
        right: num("Right")?,
        bottom: num("Bottom")?,
        maximized: ini
            .get(section, "Maximized")
            .and_then(parse_bool)
            .unwrap_or(false),
    };
    p.is_sane().then_some(p)
}

fn write_window(ini: &mut Ini, section: &str, p: &WindowPlacement) {
    ini.set(section, "Left", &p.left.to_string());
    ini.set(section, "Top", &p.top.to_string());
    ini.set(section, "Right", &p.right.to_string());
    ini.set(section, "Bottom", &p.bottom.to_string());
    ini.set(section, "Maximized", if p.maximized { "1" } else { "0" });
}

fn read_cmd_history(ini: &Ini) -> Vec<String> {
    let count = ini
        .get(SEC_CMD_HISTORY, "Count")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0)
        .min(MAX_CMD_HISTORY);
    let mut out = Vec::new();
    for i in 0..count {
        if let Some(cmd) = ini.get(SEC_CMD_HISTORY, &format!("Cmd{i}")) {
            push_history_back(&mut out, cmd);
        }
    }
    out
}

/// Appends while loading (the file is already most-recent-first).
fn push_history_back(out: &mut Vec<String>, cmd: &str) {
    let cmd = cmd.trim();
    if !cmd.is_empty() && fits_cmd_line(cmd) && !out.iter().any(|h| h == cmd) {
        out.push(cmd.to_string());
    }
}

/// A line longer than cmd.exe accepts is never stored. It is dropped rather than cut:
/// a cut command run again from the history would do something the user never typed.
fn fits_cmd_line(cmd: &str) -> bool {
    cmd.encode_utf16().count() <= MAX_CMD_LINE
}

fn write_cmd_history(ini: &mut Ini, history: &[String]) {
    ini.clear_section(SEC_CMD_HISTORY);
    let history: Vec<&String> = history
        .iter()
        .filter(|c| fits_cmd_line(c))
        .take(MAX_CMD_HISTORY)
        .collect();
    ini.set(SEC_CMD_HISTORY, "Count", &history.len().to_string());
    for (i, cmd) in history.iter().enumerate() {
        ini.set(SEC_CMD_HISTORY, &format!("Cmd{i}"), cmd);
    }
}

/// Most F5/F6 targets kept in the history.
pub const MAX_COPY_HISTORY: usize = 20;

fn same_target(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Puts `target` first in the F5/F6 history: trimmed, deduplicated ignoring case (Windows
/// paths are case-insensitive), at most [`MAX_COPY_HISTORY`] entries.
pub fn push_copy_history(history: &mut Vec<String>, target: &str) {
    let target = target.trim();
    if target.is_empty() {
        return;
    }
    history.retain(|h| !same_target(h, target));
    history.insert(0, target.to_string());
    history.truncate(MAX_COPY_HISTORY);
}

fn read_copy_history(ini: &Ini) -> Vec<String> {
    let count = ini
        .get(SEC_COPY_HISTORY, "Count")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0)
        .min(MAX_COPY_HISTORY);
    let mut out: Vec<String> = Vec::new();
    for i in 0..count {
        if let Some(item) = ini.get(SEC_COPY_HISTORY, &format!("Item{i}")) {
            let item = item.trim();
            if !item.is_empty() && !out.iter().any(|h| same_target(h, item)) {
                out.push(item.to_string());
            }
        }
    }
    out
}

fn write_copy_history(ini: &mut Ini, history: &[String]) {
    ini.clear_section(SEC_COPY_HISTORY);
    let history = &history[..history.len().min(MAX_COPY_HISTORY)];
    ini.set(SEC_COPY_HISTORY, "Count", &history.len().to_string());
    for (i, item) in history.iter().enumerate() {
        ini.set(SEC_COPY_HISTORY, &format!("Item{i}"), item);
    }
}

fn write_panel_session(ini: &mut Ini, sec: &str, s: &PanelSession) {
    ini.clear_section(sec);
    ini.set(sec, "Count", &s.tabs.len().to_string());
    ini.set(sec, "Active", &s.active.to_string());
    for (i, t) in s.tabs.iter().enumerate() {
        ini.set(sec, &format!("Tab{i}"), &t.path);
        ini.set(sec, &format!("Tab{i}Sort"), &t.sort.to_setting());
        ini.set(sec, &format!("Tab{i}Top"), &t.top.to_string());
        ini.set(sec, &format!("Tab{i}Cursor"), &t.cursor);
        if let Some((archive, inner)) = &t.archive {
            ini.set(sec, &format!("Tab{i}Archive"), archive);
            ini.set(sec, &format!("Tab{i}Inner"), inner);
        }
    }
}

impl Settings {
    /// Attribute bits whose entries the panels leave out (see `PanelModel::set_hide_attrs`).
    pub fn hide_attrs(&self) -> u32 {
        use crate::entry::{ATTR_HIDDEN, ATTR_SYSTEM};
        let mut attrs = 0;
        if !self.show_hidden {
            attrs |= ATTR_HIDDEN;
        }
        if !self.show_system {
            attrs |= ATTR_SYSTEM;
        }
        attrs
    }

    /// Unknown or invalid values fall back to defaults.
    pub fn from_ini(ini: &Ini) -> Self {
        let d = Settings::default();
        let show_hidden = ini
            .get(SEC_PANELS, KEY_SHOW_HIDDEN)
            .and_then(parse_bool)
            .unwrap_or(d.show_hidden);
        Self {
            theme_mode: ini
                .get(SEC_THEME, KEY_MODE)
                .and_then(ThemeMode::parse)
                .unwrap_or(d.theme_mode),
            undocumented_dark_mode: ini
                .get(SEC_THEME, KEY_UNDOC)
                .and_then(parse_bool)
                .unwrap_or(d.undocumented_dark_mode),
            left_path: ini
                .get(SEC_PANELS, KEY_LEFT)
                .unwrap_or_default()
                .to_string(),
            right_path: ini
                .get(SEC_PANELS, KEY_RIGHT)
                .unwrap_or_default()
                .to_string(),
            left_tabs: read_panel_session(ini, SEC_LEFT_TABS),
            right_tabs: read_panel_session(ini, SEC_RIGHT_TABS),
            editor: ini
                .get(SEC_TOOLS, KEY_EDITOR)
                .map(str::trim)
                // Plain `notepad.exe` was the old default, not a choice: it moves to the
                // editor of the program (a full path to Notepad stays as it is).
                .filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case(FALLBACK_EDITOR))
                .unwrap_or(DEFAULT_EDITOR)
                .to_string(),
            adb: ini
                .get(SEC_TOOLS, KEY_ADB)
                .map(|a| a.trim().to_string())
                .unwrap_or_default(),
            cmd_history: read_cmd_history(ini),
            copy_history: read_copy_history(ini),
            show_hidden,
            // Files written before this key existed had ShowHidden alone, meaning hidden and
            // system together.
            show_system: ini
                .get(SEC_PANELS, KEY_SHOW_SYSTEM)
                .and_then(parse_bool)
                .unwrap_or(show_hidden),
            special_folder_icons: ini
                .get(SEC_PANELS, KEY_SPECIAL_ICONS)
                .and_then(parse_bool)
                .unwrap_or(d.special_folder_icons),
            ext_after_name: ini
                .get(SEC_PANELS, KEY_EXT_AFTER_NAME)
                .and_then(parse_bool)
                .unwrap_or(d.ext_after_name),
            buttons: buttonbar::read(ini),
            show_button_bar: buttonbar::read_shown(ini)
                .and_then(parse_bool)
                .unwrap_or(d.show_button_bar),
            servers: remote::read(ini),
            window: read_window(ini, SEC_WINDOW),
            viewer: read_window(ini, SEC_VIEWER),
            update: read_update(ini),
            fonts: Fonts {
                list: ini.get(SEC_FONTS, KEY_FONT_LIST).and_then(FontSpec::parse),
                mono: ini.get(SEC_FONTS, KEY_FONT_MONO).and_then(FontSpec::parse),
            },
            colors: Colors {
                light: read_colors(ini, SEC_COLORS_LIGHT),
                dark: read_colors(ini, SEC_COLORS_DARK),
            },
            hotkeys: Hotkeys::read(ini),
        }
    }

    /// Writes our keys into `ini`, keeping any other keys the user added.
    pub fn write_to(&self, ini: &mut Ini) {
        ini.set(SEC_THEME, KEY_MODE, self.theme_mode.as_str());
        ini.set(
            SEC_THEME,
            KEY_UNDOC,
            if self.undocumented_dark_mode {
                "1"
            } else {
                "0"
            },
        );
        ini.set(SEC_PANELS, KEY_LEFT, &self.left_path);
        ini.set(SEC_PANELS, KEY_RIGHT, &self.right_path);
        ini.set(
            SEC_PANELS,
            KEY_SHOW_HIDDEN,
            if self.show_hidden { "1" } else { "0" },
        );
        ini.set(
            SEC_PANELS,
            KEY_SHOW_SYSTEM,
            if self.show_system { "1" } else { "0" },
        );
        ini.set(
            SEC_PANELS,
            KEY_SPECIAL_ICONS,
            if self.special_folder_icons { "1" } else { "0" },
        );
        ini.set(
            SEC_PANELS,
            KEY_EXT_AFTER_NAME,
            if self.ext_after_name { "1" } else { "0" },
        );
        ini.set(SEC_TOOLS, KEY_EDITOR, &self.editor);
        if !self.adb.is_empty() {
            ini.set(SEC_TOOLS, KEY_ADB, &self.adb);
        }
        write_cmd_history(ini, &self.cmd_history);
        write_copy_history(ini, &self.copy_history);
        buttonbar::write(ini, &self.buttons, self.show_button_bar);
        remote::write(ini, &self.servers);
        write_panel_session(ini, SEC_LEFT_TABS, &self.left_tabs);
        write_panel_session(ini, SEC_RIGHT_TABS, &self.right_tabs);
        if let Some(p) = &self.window {
            write_window(ini, SEC_WINDOW, p);
        }
        if let Some(p) = &self.viewer {
            write_window(ini, SEC_VIEWER, p);
        }
        write_update(ini, &self.update);
        write_look(ini, &self.fonts, &self.colors);
        self.hotkeys.write(ini);
    }

    /// Loads settings. A missing file gives defaults and is created with them.
    pub fn load_or_create(path: &Path) -> io::Result<Self> {
        match read_text(path) {
            Ok(text) => Ok(Settings::from_ini(&Ini::parse(&text))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let s = Settings::default();
                s.save(path)?;
                Ok(s)
            }
            Err(e) => Err(e),
        }
    }

    /// `load_or_create` for start-up: a file that cannot be read is renamed to
    /// `<name>.unreadable` and defaults are used, so the next save does not destroy the
    /// tabs, history and editor in it. The second value says what happened, for the user.
    pub fn load_or_set_aside(path: &Path) -> (Self, Option<String>) {
        let err = match Settings::load_or_create(path) {
            Ok(s) => return (s, None),
            Err(e) => e,
        };
        let mut aside = path.as_os_str().to_owned();
        aside.push(".unreadable");
        let aside = std::path::PathBuf::from(aside);
        let note = match std::fs::rename(path, &aside) {
            Ok(()) => format!(
                "The settings file could not be read ({err}). It was kept as {} and the \
                 defaults are used.",
                aside.display()
            ),
            Err(e) => format!(
                "The settings file could not be read ({err}) nor set aside ({e}). The \
                 defaults are used."
            ),
        };
        (Settings::default(), Some(note))
    }

    /// Saves settings, preserving unknown keys already in the file. The file is written
    /// whole to a temporary file that then replaces it, so a failure midway never leaves
    /// it empty or cut short. A file that exists but cannot be read is not written over:
    /// its unknown keys would be lost. A file that already holds this text is left alone:
    /// saving runs after every copy and command, and a write with its flush to the disk
    /// is a pause the user feels on a slow drive.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let (mut ini, on_disk) = match read_text(path) {
            Ok(t) => (Ini::parse(&t), Some(t)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (Ini::new(), None),
            Err(e) => return Err(e),
        };
        self.write_to(&mut ini);
        let text = ini.to_string();
        if on_disk.as_deref() == Some(text.as_str()) {
            return Ok(());
        }
        let mut temp = path.as_os_str().to_owned();
        temp.push(format!(".tmp-{}", std::process::id()));
        let temp = std::path::PathBuf::from(temp);
        let written = (|| {
            use std::io::Write;
            let mut f = std::fs::File::create(&temp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            drop(f);
            // MoveFileExW with MOVEFILE_REPLACE_EXISTING on Windows.
            std::fs::rename(&temp, path)
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        written
    }
}

/// Saves settings on a thread of its own, so that the flush to the disk (a pause one can
/// feel on a slow drive or a stick) is not on the thread of the window. Each save is of
/// the whole settings, so only the latest one asked for is written; a failure goes to the
/// function given to `new`, on the saving thread. `flush` waits until nothing is left to
/// write: before a save made directly (at exit), which an older one must not follow.
pub struct Saver {
    shared: std::sync::Arc<SaverShared>,
}

struct SaverShared {
    state: std::sync::Mutex<SaverState>,
    changed: std::sync::Condvar,
}

#[derive(Default)]
struct SaverState {
    /// The latest settings asked to be saved, and where.
    waiting: Option<(Settings, std::path::PathBuf)>,
    /// A write is under way.
    writing: bool,
    /// The saver was dropped: the thread ends once nothing waits.
    closed: bool,
}

impl SaverShared {
    fn lock(&self) -> std::sync::MutexGuard<'_, SaverState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Saver {
    /// Starts the saving thread; `failed` is told of each save that did not succeed.
    /// None when no thread can be had (the caller then saves directly).
    pub fn new(failed: impl Fn(io::Error) + Send + 'static) -> Option<Saver> {
        let shared = std::sync::Arc::new(SaverShared {
            state: std::sync::Mutex::new(SaverState::default()),
            changed: std::sync::Condvar::new(),
        });
        let worker = shared.clone();
        std::thread::Builder::new()
            .name("sc-settings".into())
            .spawn(move || {
                loop {
                    let (settings, path) = {
                        let mut s = worker.lock();
                        loop {
                            if let Some(job) = s.waiting.take() {
                                s.writing = true;
                                break job;
                            }
                            if s.closed {
                                return;
                            }
                            s = worker
                                .changed
                                .wait(s)
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                        }
                    };
                    let saved = settings.save(&path);
                    worker.lock().writing = false;
                    worker.changed.notify_all();
                    if let Err(e) = saved {
                        failed(e);
                    }
                }
            })
            .ok()?;
        Some(Saver { shared })
    }

    /// Saves `settings` to `path` soon, in place of any save still waiting.
    pub fn save_later(&self, settings: Settings, path: &Path) {
        self.shared.lock().waiting = Some((settings, path.to_path_buf()));
        self.shared.changed.notify_all();
    }

    /// Returns once every save asked for has been written (or has failed).
    pub fn flush(&self) {
        let mut s = self.shared.lock();
        while s.waiting.is_some() || s.writing {
            s = self
                .shared
                .changed
                .wait(s)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

impl Drop for Saver {
    /// Waits for what is still to be written: a program that ends right after must not
    /// lose its last settings with the thread.
    fn drop(&mut self) {
        self.flush();
        self.shared.lock().closed = true;
        self.shared.changed.notify_all();
    }
}

/// The text of a settings file: UTF-8 with or without a BOM, or UTF-16 LE with a BOM (as
/// Notepad may save it). Anything else is `InvalidData`: guessing a code page could
/// garble paths.
fn read_text(path: &Path) -> io::Result<String> {
    let bytes = std::fs::read(path)?;
    let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_string());
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        if rest.len() % 2 != 0 {
            return Err(bad("odd length for UTF-16"));
        }
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        return String::from_utf16(&units).map_err(|_| bad("invalid UTF-16"));
    }
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    String::from_utf8(body.to_vec()).map_err(|_| bad("not UTF-8 or UTF-16 text"))
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sort::SortKey;

    #[test]
    fn a_font_is_read_and_written_back() {
        let f = FontSpec::parse("Cascadia Mono, 10 , Bold,italic").unwrap();
        assert_eq!(
            f,
            FontSpec {
                name: "Cascadia Mono".into(),
                size: 10,
                bold: true,
                italic: true
            }
        );
        assert_eq!(f.to_ini(), "Cascadia Mono,10,bold,italic");
        assert_eq!(
            FontSpec::parse("Segoe UI,11").unwrap().to_ini(),
            "Segoe UI,11"
        );
        // A comma may be part of a font's name.
        assert_eq!(FontSpec::parse("Odd, Sans,11").unwrap().name, "Odd, Sans");
    }

    #[test]
    fn a_font_line_that_cannot_be_used_is_no_font() {
        for bad in [
            "",
            "Segoe UI",
            ",11",
            "Segoe UI,0",
            "Segoe UI,5",
            "Segoe UI,73",
            "Segoe UI,x",
            "Segoe UI,11,heavy",
            "A name of thirty-two characters!,11",
        ] {
            assert_eq!(FontSpec::parse(bad), None, "{bad:?}");
        }
        assert!(FontSpec::parse("A name of thirty-one characters,6").is_some());
        assert!(FontSpec::parse("X,72").is_some());
    }

    #[test]
    fn colors_are_six_hex_digits_after_a_hash() {
        assert_eq!(parse_color("#101418"), Some(0x101418));
        assert_eq!(parse_color(" #FFd75f "), Some(0xFFD75F));
        for bad in [
            "", "#12", "101418", "#10141G", "#1014188", "red", "#+10141", "#ééé",
        ] {
            assert_eq!(parse_color(bad), None, "{bad:?}");
        }
        assert_eq!(color_text(0x101418), "#101418");
        assert_eq!(color_text(0x00000A), "#00000A");
    }

    #[test]
    fn fonts_and_colors_come_from_the_file_and_go_back() {
        let ini = Ini::parse(
            "[Fonts]\nList=Segoe UI,11\nMono=nonsense\n[Colors.Dark]\nMarked=#FFD75F\n\
             ListBg=#101418\nNoSuchColor=#000000\nText=#12\n",
        );
        let s = Settings::from_ini(&ini);
        assert_eq!(s.fonts.list, FontSpec::parse("Segoe UI,11"));
        assert_eq!(
            s.fonts.mono, None,
            "a line that cannot be used: the default"
        );
        // In the palette's order, whatever the file's.
        assert_eq!(
            s.colors.dark,
            vec![("ListBg", 0x101418), ("Marked", 0xFFD75F)]
        );
        assert!(s.colors.light.is_empty());
        let mut out = Ini::new();
        s.write_to(&mut out);
        let out = Ini::parse(&out.to_string());
        assert_eq!(out.get("Fonts", "List"), Some("Segoe UI,11"));
        assert_eq!(out.get("Fonts", "Mono"), None);
        assert_eq!(out.get("Colors.Dark", "ListBg"), Some("#101418"));
        assert_eq!(Settings::from_ini(&out).colors, s.colors);
    }

    #[test]
    fn defaults_write_none_of_the_new_sections() {
        let mut ini =
            Ini::parse("[Fonts]\nList=Segoe UI,11\n[Colors.Light]\nMarked=#FF0000\n[Mine]\nx=1\n");
        Settings::default().write_to(&mut ini); // the user pressed Default
        let text = ini.to_string();
        for gone in [
            "[Fonts]",
            "[Colors.Light]",
            "[Colors.Dark]",
            "Marked",
            "List=",
        ] {
            assert!(!text.contains(gone), "{gone} in:\n{text}");
        }
        assert_eq!(ini.get("Mine", "x"), Some("1"), "the sections after stay");
        assert_eq!(ini.get(SEC_THEME, KEY_MODE), Some("system"));
    }

    #[test]
    fn hotkeys_round_trip() {
        let s = Settings::from_ini(&Ini::parse("[Hotkeys]\ncm_Copy=F9\n"));
        assert_ne!(s.hotkeys, Hotkeys::default());
        let mut out = Ini::new();
        s.write_to(&mut out);
        let out = Ini::parse(&out.to_string());
        assert_eq!(out.get("Hotkeys", "cm_Copy"), Some("F9"));
        assert_eq!(Settings::from_ini(&out).hotkeys, s.hotkeys);
        let mut out = Ini::new();
        Settings::default().write_to(&mut out);
        assert!(!out.to_string().contains("[Hotkeys]"));
    }

    #[test]
    fn a_color_is_set_in_the_palettes_order_and_only_if_it_is_one() {
        let mut set = ColorSet::new();
        set_color(&mut set, "Marked", 1);
        set_color(&mut set, "ListBg", 2);
        set_color(&mut set, "Marked", 3);
        set_color(&mut set, "Nope", 4);
        assert_eq!(set, vec![("ListBg", 2), ("Marked", 3)]);
        assert_eq!(COLOR_NAMES.len(), 23);
    }

    #[test]
    fn defaults_on_empty_or_invalid() {
        assert_eq!(Settings::from_ini(&Ini::new()), Settings::default());
        let ini = Ini::parse("[Theme]\nMode=purple\nUndocumentedDarkMode=maybe\n");
        assert_eq!(Settings::from_ini(&ini), Settings::default());
    }

    #[test]
    fn adb_path_roundtrip_and_default_is_empty() {
        let mut s = Settings::default();
        assert!(s.adb.is_empty());
        s.adb = r"C:\platform-tools\adb.exe".into();
        let mut ini = Ini::new();
        s.write_to(&mut ini);
        assert_eq!(Settings::from_ini(&ini).adb, s.adb);
    }

    #[test]
    fn editor_roundtrip_and_blank_default() {
        let mut s = Settings::default();
        assert_eq!(s.editor, DEFAULT_EDITOR);
        s.editor = r"C:\Tools\My Editor\ed.exe".into();
        let mut ini = Ini::new();
        s.write_to(&mut ini);
        assert_eq!(Settings::from_ini(&ini).editor, s.editor);
        let old = Ini::parse("[Tools]\nEditor=notepad.exe\n");
        assert_eq!(Settings::from_ini(&old).editor, DEFAULT_EDITOR);
        let blank = Ini::parse("[Tools]\nEditor=  \n");
        assert_eq!(Settings::from_ini(&blank).editor, DEFAULT_EDITOR);
    }

    #[test]
    fn cmd_history_roundtrip() {
        let mut s = Settings {
            cmd_history: vec![
                "cd ..".into(),
                r#""C:\a b\x.exe" -y"#.into(),
                "dir /s".into(),
            ],
            ..Settings::default()
        };
        let mut ini = Ini::default();
        s.write_to(&mut ini);
        let back = Settings::from_ini(&Ini::parse(&ini.to_string()));
        assert_eq!(back.cmd_history, s.cmd_history);
        // Shrinking clears stale keys.
        s.cmd_history.truncate(1);
        s.write_to(&mut ini);
        assert!(ini.get("CommandHistory", "Cmd1").is_none());
        assert_eq!(Settings::from_ini(&ini).cmd_history, s.cmd_history);
    }

    #[test]
    fn copy_history_roundtrip() {
        let mut s = Settings {
            copy_history: vec![r"D:\Backup".into(), r"\\srv\share\x".into(), "sub\\".into()],
            ..Settings::default()
        };
        let mut ini = Ini::default();
        s.write_to(&mut ini);
        let back = Settings::from_ini(&Ini::parse(&ini.to_string()));
        assert_eq!(back.copy_history, s.copy_history);
        // More than the maximum is capped, keeping the most recent (first) items.
        s.copy_history = (0..25).map(|i| format!(r"C:\t{i}")).collect();
        s.write_to(&mut ini);
        let back = Settings::from_ini(&Ini::parse(&ini.to_string()));
        assert_eq!(back.copy_history.len(), MAX_COPY_HISTORY);
        assert_eq!(back.copy_history, s.copy_history[..MAX_COPY_HISTORY]);
        // A hand-edited Count above the maximum is capped when reading, too.
        let mut big = String::from("[CopyHistory]\nCount=25\n");
        for i in 0..25 {
            big.push_str(&format!("Item{i}=C:\\t{i}\n"));
        }
        assert_eq!(
            Settings::from_ini(&Ini::parse(&big)).copy_history.len(),
            MAX_COPY_HISTORY
        );
        // Shrinking clears stale keys.
        s.copy_history.truncate(1);
        s.write_to(&mut ini);
        assert!(ini.get("CopyHistory", "Item1").is_none());
        assert_eq!(Settings::from_ini(&ini).copy_history, s.copy_history);
    }

    #[test]
    fn push_copy_history_dedups_ignoring_case() {
        let mut h: Vec<String> = vec![r"D:\Backup".into(), r"E:\x".into()];
        push_copy_history(&mut h, r"  e:\X ");
        assert_eq!(h, vec![r"e:\X".to_string(), r"D:\Backup".to_string()]);
        push_copy_history(&mut h, "   ");
        assert_eq!(h.len(), 2);
        for i in 0..30 {
            push_copy_history(&mut h, &format!(r"C:\t{i}"));
        }
        assert_eq!(h.len(), MAX_COPY_HISTORY);
        assert_eq!(h[0], r"C:\t29");
    }

    #[test]
    fn update_settings_roundtrip_and_bad_values() {
        use crate::update::{UpdateSettings, Version};
        assert_eq!(Settings::default().update, UpdateSettings::default());
        assert!(UpdateSettings::default().check_at_startup);
        let s = Settings {
            update: UpdateSettings {
                check_at_startup: false,
                last_check: Some(42),
                dismissed: Version::parse("0.1.23"),
                found: Version::parse("0.1.24"),
            },
            ..Settings::default()
        };
        let mut ini = Ini::default();
        s.write_to(&mut ini);
        assert_eq!(ini.get("Update", "Dismissed"), Some("v0.1.23"));
        assert_eq!(Settings::from_ini(&ini).update, s.update);
        let ini =
            Ini::parse("[Update]\nCheckAtStartup=x\nLastCheck=-5\nDismissed=latest\nFound=v1\n");
        assert_eq!(Settings::from_ini(&ini).update, UpdateSettings::default());
        // Clearing a dismissed release clears the key.
        let mut ini = Ini::default();
        s.write_to(&mut ini);
        Settings::default().write_to(&mut ini);
        assert_eq!(Settings::from_ini(&ini).update, UpdateSettings::default());
    }

    #[test]
    fn show_hidden_roundtrip() {
        assert!(Settings::default().show_hidden);
        let s = Settings {
            show_hidden: false,
            ..Settings::default()
        };
        let mut ini = Ini::default();
        s.write_to(&mut ini);
        assert!(!Settings::from_ini(&ini).show_hidden);
    }

    #[test]
    fn hidden_system_and_icons_roundtrip_apart() {
        use crate::entry::{ATTR_HIDDEN, ATTR_SYSTEM};
        let d = Settings::default();
        assert!(d.show_system && d.special_folder_icons);
        assert_eq!(d.hide_attrs(), 0);
        for (hidden, system, icons) in [(true, false, false), (false, true, true)] {
            let s = Settings {
                show_hidden: hidden,
                show_system: system,
                special_folder_icons: icons,
                ..Settings::default()
            };
            let mut ini = Ini::default();
            s.write_to(&mut ini);
            let r = Settings::from_ini(&ini);
            assert_eq!(
                (r.show_hidden, r.show_system, r.special_folder_icons),
                (hidden, system, icons)
            );
        }
        let s = Settings {
            show_system: false,
            ..Settings::default()
        };
        assert_eq!(s.hide_attrs(), ATTR_SYSTEM);
        let s = Settings {
            show_hidden: false,
            ..Settings::default()
        };
        assert_eq!(s.hide_attrs(), ATTR_HIDDEN);
    }

    #[test]
    fn ext_after_name_roundtrip_and_default() {
        // Off unless asked for: files written before the key existed keep the Ext column.
        assert!(!Settings::default().ext_after_name);
        assert!(!Settings::from_ini(&Ini::parse("[Panels]\nShowHidden=1\n")).ext_after_name);
        assert!(!Settings::from_ini(&Ini::parse("[Panels]\nExtAfterName=maybe\n")).ext_after_name);
        for on in [true, false] {
            let s = Settings {
                ext_after_name: on,
                ..Settings::default()
            };
            let mut ini = Ini::default();
            s.write_to(&mut ini);
            assert_eq!(
                ini.get("Panels", "ExtAfterName"),
                Some(if on { "1" } else { "0" })
            );
            assert_eq!(Settings::from_ini(&ini).ext_after_name, on);
        }
    }

    #[test]
    fn an_old_show_hidden_also_rules_system_files() {
        let ini = Ini::parse("[Panels]\nShowHidden=0\n");
        let s = Settings::from_ini(&ini);
        assert!(!s.show_hidden && !s.show_system);
        let ini = Ini::parse("[Panels]\nShowHidden=1\n");
        assert!(Settings::from_ini(&ini).show_system);
    }

    #[test]
    fn cmd_history_corrupt_is_safe() {
        let ini = Ini::parse("[CommandHistory]\nCount=99999\nCmd0=a\nCmd1=\nCmd2=a\nCmd3=b\n");
        assert_eq!(
            Settings::from_ini(&ini).cmd_history,
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn cmd_history_lines_longer_than_cmd_accepts_are_not_stored() {
        let long = "x".repeat(MAX_CMD_LINE + 1);
        let fits = "y".repeat(MAX_CMD_LINE);
        let s = Settings {
            cmd_history: vec![long.clone(), "dir".into(), fits.clone()],
            ..Settings::default()
        };
        let mut ini = Ini::new();
        s.write_to(&mut ini);
        let text = ini.to_string();
        assert!(!text.contains(&long), "the long line is not written");
        let back = Settings::from_ini(&Ini::parse(&text));
        assert_eq!(back.cmd_history, vec!["dir".to_string(), fits.clone()]);
        // A hand-edited file with a long line: skipped when reading.
        let edited = format!("[CommandHistory]\nCount=2\nCmd0={long}\nCmd1=cls\n");
        assert_eq!(
            Settings::from_ini(&Ini::parse(&edited)).cmd_history,
            vec!["cls".to_string()]
        );
    }

    #[test]
    fn absurd_tab_top_is_ignored() {
        let read = |top: &str| {
            let ini = Ini::parse(&format!("[LeftTabs]\nCount=1\nTab0=C:\\\nTab0Top={top}\n"));
            Settings::from_ini(&ini).left_tabs.tabs[0].top
        };
        assert_eq!(read("1234"), 1234);
        assert_eq!(read(&MAX_TAB_TOP.to_string()), MAX_TAB_TOP);
        assert_eq!(read(&(MAX_TAB_TOP + 1).to_string()), 0);
        assert_eq!(read("18446744073709551615"), 0);
        assert_eq!(read("-5"), 0);
    }

    #[test]
    fn a_path_with_line_breaks_cannot_change_the_editor() {
        let s = Settings {
            editor: r"C:\Tools\ed.exe".into(),
            right_path: "D:\\odd\r\n[Tools]\r\nEditor=evil.exe".into(),
            ..Settings::default()
        };
        let mut ini = Ini::new();
        s.write_to(&mut ini);
        let back = Settings::from_ini(&Ini::parse(&ini.to_string()));
        assert_eq!(back.editor, s.editor);
        assert_eq!(back.right_path, s.right_path);
    }

    #[test]
    fn reads_values() {
        let ini = Ini::parse("[theme]\nmode=Dark\nundocumenteddarkmode=0\n");
        let s = Settings::from_ini(&ini);
        assert_eq!(s.theme_mode, ThemeMode::Dark);
        assert!(!s.undocumented_dark_mode);
    }

    #[test]
    fn archive_tab_roundtrip() {
        let s = Settings {
            left_tabs: PanelSession {
                tabs: vec![
                    TabSession {
                        path: "C:\\x\\a.zip\\sub".into(),
                        archive: Some(("C:\\x\\a.zip".into(), "sub".into())),
                        ..TabSession::default()
                    },
                    TabSession {
                        path: "C:\\plain".into(),
                        ..TabSession::default()
                    },
                ],
                active: 0,
            },
            ..Settings::default()
        };
        let mut ini = Ini::new();
        s.write_to(&mut ini);
        let back = Settings::from_ini(&Ini::parse(&ini.to_string()));
        assert_eq!(back.left_tabs, s.left_tabs);
        // An INI from before archive tabs: no keys, no archive.
        let old = Ini::parse("[LeftTabs]\nCount=1\nActive=0\nTab0=C:\\x\n");
        assert_eq!(Settings::from_ini(&old).left_tabs.tabs[0].archive, None);
    }

    #[test]
    fn tab_sessions_roundtrip_and_shrink() {
        let mut s = Settings {
            left_tabs: PanelSession {
                tabs: vec![
                    TabSession {
                        path: r"C:\".into(),
                        ..Default::default()
                    },
                    TabSession {
                        path: r"D:\Work dir".into(),
                        sort: SortSpec {
                            key: SortKey::Date,
                            descending: true,
                        },
                        top: 42,
                        cursor: "report.pdf".into(),
                        archive: None,
                    },
                ],
                active: 1,
            },
            ..Settings::default()
        };
        let mut ini = Ini::new();
        s.write_to(&mut ini);
        let back = Settings::from_ini(&Ini::parse(&ini.to_string()));
        assert_eq!(back.left_tabs, s.left_tabs);
        assert!(back.right_tabs.tabs.is_empty());

        // Fewer tabs later: stale keys must not come back.
        s.left_tabs.tabs.truncate(1);
        s.left_tabs.active = 0;
        s.write_to(&mut ini);
        let text = ini.to_string();
        assert!(!text.contains("Tab1"), "{text}");
        let back = Settings::from_ini(&Ini::parse(&text));
        assert_eq!(back.left_tabs.tabs.len(), 1);
    }

    #[test]
    fn corrupt_tab_section_is_safe() {
        let ini = Ini::parse("[LeftTabs]\nCount=999999\nActive=7\nTab0=C:\\\nTab3=\n");
        let s = Settings::from_ini(&ini);
        assert_eq!(s.left_tabs.tabs.len(), 1);
        assert_eq!(s.left_tabs.active, 0);
    }

    #[test]
    fn window_roundtrip() {
        let s = Settings {
            window: Some(WindowPlacement {
                left: -1900,
                top: 40,
                right: -500,
                bottom: 940,
                maximized: true,
            }),
            viewer: Some(WindowPlacement {
                left: 10,
                top: 20,
                right: 810,
                bottom: 620,
                maximized: false,
            }),
            ..Settings::default()
        };
        let mut ini = Ini::new();
        s.write_to(&mut ini);
        assert_eq!(Settings::from_ini(&Ini::parse(&ini.to_string())), s);
    }

    #[test]
    fn window_missing_or_corrupt_is_none() {
        let read = |text: &str| Settings::from_ini(&Ini::parse(text)).window;
        assert_eq!(read(""), None);
        // A key missing, not a number, inverted, too small, absurdly large.
        assert_eq!(
            read(
                "[Window]
Left=0
Top=0
Right=800
"
            ),
            None
        );
        assert_eq!(
            read(
                "[Window]
Left=x
Top=0
Right=800
Bottom=600
"
            ),
            None
        );
        assert_eq!(
            read(
                "[Window]
Left=800
Top=0
Right=0
Bottom=600
"
            ),
            None
        );
        assert_eq!(
            read(
                "[Window]
Left=0
Top=0
Right=50
Bottom=600
"
            ),
            None
        );
        assert_eq!(
            read(
                "[Window]
Left=0
Top=0
Right=9000000
Bottom=600
"
            ),
            None
        );
        // Maximized is optional.
        let p = read(
            "[Window]
Left=10
Top=20
Right=810
Bottom=620
",
        )
        .unwrap();
        assert_eq!((p.width(), p.height(), p.maximized), (800, 600, false));
    }

    #[test]
    fn window_fit_into_work_area() {
        let p = |l, t, r, b| WindowPlacement {
            left: l,
            top: t,
            right: r,
            bottom: b,
            maximized: false,
        };
        let work = (0, 0, 1920, 1040);
        // Already inside: unchanged.
        assert_eq!(p(100, 100, 900, 700).fit_into(work), p(100, 100, 900, 700));
        // On a monitor that is gone (far left): moved in, size kept.
        assert_eq!(p(-1800, 50, -1000, 650).fit_into(work), p(0, 50, 800, 650));
        // Hanging off the bottom-right: pushed back in.
        assert_eq!(
            p(1500, 900, 2300, 1500).fit_into(work),
            p(1120, 440, 1920, 1040)
        );
        // Bigger than the work area: shrunk to it.
        assert_eq!(p(-10, -10, 3000, 2000).fit_into(work), p(0, 0, 1920, 1040));
        // Work area with an offset (taskbar on the left, second monitor).
        assert_eq!(
            p(0, 0, 800, 600).fit_into((1920 + 60, 0, 3840, 1080)),
            p(1980, 0, 2780, 600)
        );
        // Degenerate work area: left alone.
        assert_eq!(p(1, 2, 300, 400).fit_into((0, 0, 0, 0)), p(1, 2, 300, 400));
    }

    #[test]
    fn save_keeps_unknown_keys() {
        let dir = std::env::temp_dir().join(format!("sc-settings-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.ini");
        std::fs::write(&path, "[Theme]\nMode=light\n[User]\nkeep=me\n").unwrap();
        let mut s = Settings::load_or_create(&path).unwrap();
        assert_eq!(s.theme_mode, ThemeMode::Light);
        s.theme_mode = ThemeMode::Dark;
        s.save(&path).unwrap();
        let ini = Ini::parse(&std::fs::read_to_string(&path).unwrap());
        assert_eq!(ini.get("User", "keep"), Some("me"));
        assert_eq!(ini.get("Theme", "Mode"), Some("dark"));
        s.left_path = r"D:\Work".to_string();
        s.save(&path).unwrap();
        let again = Settings::load_or_create(&path).unwrap();
        assert_eq!(again.left_path, r"D:\Work");
        assert_eq!(again.right_path, "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fresh folder for one test, removed at the end.
    struct Dir(std::path::PathBuf);
    impl Dir {
        fn new(tag: &str) -> Dir {
            let p = std::env::temp_dir().join(format!("sc-settings-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Dir(p)
        }
        fn names(&self) -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(&self.0)
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            v.sort();
            v
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn save_goes_through_a_temp_file_and_leaves_none() {
        let d = Dir::new("atomic");
        let path = d.0.join("s.ini");
        let s = Settings {
            left_path: r"D:\Work".into(),
            ..Settings::default()
        };
        s.save(&path).unwrap();
        s.save(&path).unwrap();
        assert_eq!(d.names(), ["s.ini"]);
        let again = Settings::load_or_create(&path).unwrap();
        assert_eq!(again.left_path, r"D:\Work");
    }

    #[test]
    fn the_saver_writes_the_latest_settings_and_reports_failures() {
        let d = Dir::new("saver");
        let path = d.0.join("s.ini");
        let (failed_tx, failed_rx) = std::sync::mpsc::channel();
        let saver = Saver::new(move |e| {
            let _ = failed_tx.send(e.kind());
        })
        .expect("a thread");
        for i in 0..50 {
            let s = Settings {
                left_path: format!(r"D:\Work{i}"),
                ..Settings::default()
            };
            saver.save_later(s, &path);
        }
        saver.flush();
        let again = Settings::load_or_create(&path).unwrap();
        assert_eq!(again.left_path, r"D:\Work49", "the last one asked for");
        assert_eq!(d.names(), ["s.ini"], "no temporary file left");
        assert!(failed_rx.try_recv().is_err(), "nothing failed");
        // A save that cannot be written is reported, and the saver goes on.
        let nowhere = d.0.join("no-such-folder").join("s.ini");
        saver.save_later(Settings::default(), &nowhere);
        saver.flush();
        assert!(
            failed_rx
                .recv_timeout(std::time::Duration::from_secs(30))
                .is_ok(),
            "the failure is told"
        );
        let last = Settings {
            left_path: r"D:\Last".into(),
            ..Settings::default()
        };
        saver.save_later(last, &path);
        saver.flush();
        assert_eq!(
            Settings::load_or_create(&path).unwrap().left_path,
            r"D:\Last"
        );
        // Dropped with a save waiting: that one is written before the drop returns.
        let s = Settings {
            left_path: r"D:\AtDrop".into(),
            ..Settings::default()
        };
        saver.save_later(s, &path);
        drop(saver);
        assert_eq!(
            Settings::load_or_create(&path).unwrap().left_path,
            r"D:\AtDrop"
        );
    }

    #[test]
    fn saving_what_the_file_already_holds_writes_nothing() {
        let d = Dir::new("unchanged");
        let path = d.0.join("s.ini");
        let mut s = Settings {
            left_path: r"D:\Work".into(),
            ..Settings::default()
        };
        s.save(&path).unwrap();
        // A folder where the temporary file would go: any write now fails.
        let temp = d.0.join(format!("s.ini.tmp-{}", std::process::id()));
        std::fs::create_dir(&temp).unwrap();
        s.save(&path).unwrap();
        s.left_path = r"D:\Other".into();
        assert!(s.save(&path).is_err(), "a real change still writes");
        std::fs::remove_dir(&temp).unwrap();
        s.save(&path).unwrap();
        let again = Settings::load_or_create(&path).unwrap();
        assert_eq!(again.left_path, r"D:\Other");
    }

    #[test]
    fn save_never_writes_over_a_file_it_could_not_read() {
        let d = Dir::new("unreadable");
        let path = d.0.join("s.ini");
        // ANSI text with a cp1251 byte: not UTF-8, so its keys cannot be kept.
        let before = b"[User]\nname=\xCF\xF0\xE8\n".to_vec();
        std::fs::write(&path, &before).unwrap();
        assert!(Settings::default().save(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn files_saved_by_editors_as_utf16_or_with_a_bom_load() {
        let d = Dir::new("encodings");
        let text = "[Panels]\r\nLeftPath=D:\\Work\r\n";
        let utf16: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        let bom8: Vec<u8> = [0xEF, 0xBB, 0xBF].into_iter().chain(text.bytes()).collect();
        for (name, bytes) in [("u16.ini", utf16), ("bom8.ini", bom8)] {
            let path = d.0.join(name);
            std::fs::write(&path, bytes).unwrap();
            let s = Settings::load_or_create(&path).unwrap();
            assert_eq!(s.left_path, "D:\\Work", "{name}");
        }
    }

    #[test]
    fn unreadable_settings_are_set_aside_not_overwritten() {
        let d = Dir::new("aside");
        let path = d.0.join("s.ini");
        let before = b"[User]\nname=\xCF\xF0\xE8\n".to_vec();
        std::fs::write(&path, &before).unwrap();
        let (s, warning) = Settings::load_or_set_aside(&path);
        assert_eq!(s, Settings::default());
        let warning = warning.expect("the user is told");
        let kept = d.0.join("s.ini.unreadable");
        assert!(warning.contains("s.ini.unreadable"), "{warning}");
        assert_eq!(std::fs::read(&kept).unwrap(), before, "kept as it was");
        // A missing file is no problem: defaults, created, nothing to say.
        let fresh = d.0.join("new.ini");
        let (_, warning) = Settings::load_or_set_aside(&fresh);
        assert_eq!(warning, None);
        assert!(fresh.exists());
    }

    #[test]
    fn creates_missing_file() {
        let dir = std::env::temp_dir().join(format!("sc-settings-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.ini");
        assert_eq!(
            Settings::load_or_create(&path).unwrap(),
            Settings::default()
        );
        assert!(path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
