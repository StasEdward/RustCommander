//! Typed application settings stored in the INI file.

use crate::command::MAX_CMD_HISTORY;
use crate::ini::Ini;
use crate::sort::SortSpec;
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

/// One saved tab: what to show again after a restart.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TabSession {
    pub path: String,
    pub sort: SortSpec,
    /// First visible row.
    pub top: usize,
    /// Name of the entry under the cursor (empty: none).
    pub cursor: String,
}

/// Tabs of one panel.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PanelSession {
    pub tabs: Vec<TabSession>,
    pub active: usize,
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
    /// Command line history, most recent first.
    pub cmd_history: Vec<String>,
    /// Show entries with the hidden or system attribute.
    pub show_hidden: bool,
}

/// Default F4 editor: present on every Windows 10/11.
pub const DEFAULT_EDITOR: &str = "notepad.exe";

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
            cmd_history: Vec::new(),
            show_hidden: true,
        }
    }
}

const SEC_THEME: &str = "Theme";
const KEY_MODE: &str = "Mode";
const KEY_UNDOC: &str = "UndocumentedDarkMode";
const SEC_PANELS: &str = "Panels";
const KEY_LEFT: &str = "LeftPath";
const KEY_RIGHT: &str = "RightPath";
const KEY_SHOW_HIDDEN: &str = "ShowHidden";
const SEC_TOOLS: &str = "Tools";
const KEY_EDITOR: &str = "Editor";
const SEC_CMD_HISTORY: &str = "CommandHistory";
const SEC_LEFT_TABS: &str = "LeftTabs";
const SEC_RIGHT_TABS: &str = "RightTabs";
/// Upper bound when reading, so a corrupt Count cannot make us allocate wildly.
const MAX_TABS: usize = 200;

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
                    .unwrap_or(0),
                cursor: ini
                    .get(sec, &format!("Tab{i}Cursor"))
                    .unwrap_or_default()
                    .to_string(),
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
    if !cmd.is_empty() && !out.iter().any(|h| h == cmd) {
        out.push(cmd.to_string());
    }
}

fn write_cmd_history(ini: &mut Ini, history: &[String]) {
    ini.clear_section(SEC_CMD_HISTORY);
    let history = &history[..history.len().min(MAX_CMD_HISTORY)];
    ini.set(SEC_CMD_HISTORY, "Count", &history.len().to_string());
    for (i, cmd) in history.iter().enumerate() {
        ini.set(SEC_CMD_HISTORY, &format!("Cmd{i}"), cmd);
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
    }
}

impl Settings {
    /// Unknown or invalid values fall back to defaults.
    pub fn from_ini(ini: &Ini) -> Self {
        let d = Settings::default();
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
                .filter(|e| !e.is_empty())
                .unwrap_or(DEFAULT_EDITOR)
                .to_string(),
            cmd_history: read_cmd_history(ini),
            show_hidden: ini
                .get(SEC_PANELS, KEY_SHOW_HIDDEN)
                .and_then(parse_bool)
                .unwrap_or(d.show_hidden),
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
        ini.set(SEC_TOOLS, KEY_EDITOR, &self.editor);
        write_cmd_history(ini, &self.cmd_history);
        write_panel_session(ini, SEC_LEFT_TABS, &self.left_tabs);
        write_panel_session(ini, SEC_RIGHT_TABS, &self.right_tabs);
    }

    /// Loads settings. A missing file gives defaults and is created with them.
    pub fn load_or_create(path: &Path) -> io::Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(Settings::from_ini(&Ini::parse(&text))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let s = Settings::default();
                s.save(path)?;
                Ok(s)
            }
            Err(e) => Err(e),
        }
    }

    /// Saves settings, preserving unknown keys already in the file.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut ini = std::fs::read_to_string(path)
            .map(|t| Ini::parse(&t))
            .unwrap_or_default();
        self.write_to(&mut ini);
        std::fs::write(path, ini.to_string())
    }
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
    fn defaults_on_empty_or_invalid() {
        assert_eq!(Settings::from_ini(&Ini::new()), Settings::default());
        let ini = Ini::parse("[Theme]\nMode=purple\nUndocumentedDarkMode=maybe\n");
        assert_eq!(Settings::from_ini(&ini), Settings::default());
    }

    #[test]
    fn editor_roundtrip_and_blank_default() {
        let mut s = Settings::default();
        assert_eq!(s.editor, DEFAULT_EDITOR);
        s.editor = r"C:\Tools\My Editor\ed.exe".into();
        let mut ini = Ini::new();
        s.write_to(&mut ini);
        assert_eq!(Settings::from_ini(&ini).editor, s.editor);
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
    fn cmd_history_corrupt_is_safe() {
        let ini = Ini::parse("[CommandHistory]\nCount=99999\nCmd0=a\nCmd1=\nCmd2=a\nCmd3=b\n");
        assert_eq!(
            Settings::from_ini(&ini).cmd_history,
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn reads_values() {
        let ini = Ini::parse("[theme]\nmode=Dark\nundocumenteddarkmode=0\n");
        let s = Settings::from_ini(&ini);
        assert_eq!(s.theme_mode, ThemeMode::Dark);
        assert!(!s.undocumented_dark_mode);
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
