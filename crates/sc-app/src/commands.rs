//! The commands of the app: one table with the name of each and its default keys. The button
//! bar runs commands by name, the settings file and the Hotkeys page give them keys.

use crate::cmdbar::{BUTTONS, BarAction};
use crate::menu::{self, Cmd};
use sc_core::hotkeys::{Chord, Defaults, Found, Hotkeys, Keymap};
use std::sync::{LazyLock, RwLock};

/// Actions of a panel that are in no menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListCmd {
    NewFile,
    Rename,
    DeletePermanently,
    ParentFolder,
    RootFolder,
    OpenAsArchive,
    LeftDrives,
    RightDrives,
    NextTab,
    PrevTab,
    QuickFilter,
    FolderSizes,
    ContextMenu,
    NameToCmdLine,
    PathToCmdLine,
    CmdHistory,
}

/// What a command does: a menu item, a button of the bottom row or an action of a panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Internal {
    Menu(Cmd),
    Key(BarAction),
    List(ListCmd),
}

use Internal::{Key as K, List as L, Menu as M};

/// Each command with its name (Total Commander's where it has the command, so that buttons
/// imported from it work as they are) and its default keys, in the order of the Hotkeys page.
/// Quit has no key here: Alt+F4 is Windows' own.
const TABLE: [(Internal, &str, &str); 69] = [
    (K(BarAction::View), "cm_List", "F3"),
    (K(BarAction::Edit), "cm_Edit", "F4"),
    (L(ListCmd::NewFile), "cm_EditNewFile", "Shift+F4"),
    (K(BarAction::Copy), "cm_Copy", "F5"),
    (K(BarAction::Move), "cm_RenMov", "F6"),
    (L(ListCmd::Rename), "cm_RenameOnly", "Shift+F6"),
    (K(BarAction::NewFolder), "cm_MkDir", "F7"),
    (K(BarAction::Delete), "cm_Delete", "F8 | Del"),
    (
        L(ListCmd::DeletePermanently),
        "cm_DeletePermanently",
        "Shift+Del | Shift+F8",
    ),
    (M(Cmd::Attributes), "cm_SetAttrib", ""),
    (M(Cmd::Properties), "cm_VersionInfo", "Alt+Enter"),
    (
        L(ListCmd::ContextMenu),
        "cm_ContextMenu",
        "Shift+F10 | Menu",
    ),
    (M(Cmd::CalcSpace), "cm_GetFileSpace", "Ctrl+L"),
    (
        L(ListCmd::FolderSizes),
        "cm_CountDirContent",
        "Alt+Shift+Enter",
    ),
    (
        M(Cmd::CompareFiles),
        "cm_CompareFilesByContent",
        "Ctrl+Shift+F3",
    ),
    (M(Cmd::MultiRename), "cm_MultiRenameFiles", "Ctrl+M"),
    (M(Cmd::Pack), "cm_PackFiles", "Alt+F5"),
    (L(ListCmd::OpenAsArchive), "cm_OpenAsArchive", "Ctrl+PgDn"),
    (M(Cmd::CutToClipboard), "cm_CutToClipboard", "Ctrl+X"),
    (M(Cmd::CopyToClipboard), "cm_CopyToClipboard", "Ctrl+C"),
    (
        M(Cmd::PasteFromClipboard),
        "cm_PasteFromClipboard",
        "Ctrl+V",
    ),
    (M(Cmd::Quit), "cm_Exit", ""),
    (M(Cmd::SelectGroup), "cm_SpreadSelection", "Num +"),
    (M(Cmd::UnselectGroup), "cm_ShrinkSelection", "Num -"),
    (M(Cmd::SelectAll), "cm_SelectAll", "Ctrl+A | Ctrl+Num +"),
    (M(Cmd::UnselectAll), "cm_ClearAll", "Ctrl+Num -"),
    (M(Cmd::InvertSelection), "cm_ExchangeSelection", "Num *"),
    (
        M(Cmd::SelectSameExt),
        "cm_SelectCurrentExtension",
        "Alt+Num +",
    ),
    (M(Cmd::CopyNames), "cm_CopyNamesToClip", ""),
    (M(Cmd::CopyPaths), "cm_CopyFullNamesToClip", ""),
    (M(Cmd::Search), "cm_SearchFor", "Alt+F7"),
    (L(ListCmd::QuickFilter), "cm_QuickFilter", "Ctrl+S"),
    (M(Cmd::GoBack), "cm_GotoPreviousDir", "Alt+Left"),
    (M(Cmd::GoForward), "cm_GotoNextDir", "Alt+Right"),
    (L(ListCmd::ParentFolder), "cm_GoToParent", "Ctrl+PgUp"),
    (L(ListCmd::RootFolder), "cm_GoToRoot", "Ctrl+\\"),
    (L(ListCmd::LeftDrives), "cm_LeftOpenDrives", "Alt+F1"),
    (L(ListCmd::RightDrives), "cm_RightOpenDrives", "Alt+F2"),
    (M(Cmd::Desktop), "cm_OpenDesktop", ""),
    (M(Cmd::NewTab), "cm_OpenNewTab", "Ctrl+T"),
    (M(Cmd::CloseTab), "cm_CloseCurrentTab", "Ctrl+W"),
    (L(ListCmd::NextTab), "cm_SwitchToNextTab", "Ctrl+Tab"),
    (
        L(ListCmd::PrevTab),
        "cm_SwitchToPreviousTab",
        "Ctrl+Shift+Tab",
    ),
    (M(Cmd::CommandPrompt), "cm_ExecuteDOS", "F11"),
    (K(BarAction::PowerShell), "cm_PowerShell", "F12"),
    (
        L(ListCmd::NameToCmdLine),
        "cm_AddFilenameToCmdline",
        "Ctrl+Enter",
    ),
    (
        L(ListCmd::PathToCmdLine),
        "cm_AddPathAndFilenameToCmdline",
        "Ctrl+Shift+Enter",
    ),
    (L(ListCmd::CmdHistory), "cm_ShowCmdLineHistory", "Ctrl+Down"),
    (M(Cmd::SwapPanels), "cm_Exchange", "Ctrl+U"),
    (M(Cmd::TargetEqualsSource), "cm_MatchSrc", ""),
    (M(Cmd::CompareFolders), "cm_CompareDirs", "Shift+F2"),
    (M(Cmd::SyncFolders), "cm_FileSync", "Ctrl+Shift+F2"),
    (M(Cmd::SortName), "cm_SrcByName", "Ctrl+F3"),
    (M(Cmd::SortExt), "cm_SrcByExt", "Ctrl+F4"),
    (M(Cmd::SortDate), "cm_SrcByDateTime", "Ctrl+F5"),
    (M(Cmd::SortSize), "cm_SrcBySize", "Ctrl+F6"),
    (M(Cmd::SortReverse), "cm_SrcNegOrder", ""),
    (M(Cmd::HiddenFiles), "cm_SwitchHidSys", "Ctrl+H"),
    (M(Cmd::SystemFiles), "cm_SwitchSystemFiles", ""),
    (M(Cmd::ButtonBar), "cm_VisButtonBar", ""),
    (M(Cmd::Refresh), "cm_RereadSource", "Ctrl+R"),
    (M(Cmd::Options), "cm_Config", "Ctrl+,"),
    (M(Cmd::EditButtonBar), "cm_ButtonConfig", ""),
    (M(Cmd::ImportButtonBar), "cm_ImportButtonBar", ""),
    (M(Cmd::DarkMode), "cm_SwitchDarkmode", ""),
    (M(Cmd::SaveSettings), "cm_ConfigSaveSettings", ""),
    (M(Cmd::CheckUpdates), "cm_CheckForUpdates", ""),
    (M(Cmd::About), "cm_About", "F1"),
    (M(Cmd::Hotkeys), "cm_ShowHotkeys", ""),
];

/// The command `name` says (`cm_SearchFor`), in any case.
pub fn internal(name: &str) -> Option<Internal> {
    let entry = TABLE.iter().find(|e| e.1.eq_ignore_ascii_case(name));
    entry.map(|e| e.0)
}

/// The name of a command. Two buttons of the bottom row do what a menu item does.
pub fn name_of(what: Internal) -> &'static str {
    let what = match what {
        K(BarAction::Cmd) => M(Cmd::CommandPrompt),
        K(BarAction::Exit) => M(Cmd::Quit),
        other => other,
    };
    // Every command is in the table: tested.
    TABLE.iter().find(|e| e.0 == what).map_or("", |e| e.1)
}

/// The names and default keys, for `sc_core::hotkeys`.
pub fn defaults() -> &'static Defaults {
    static LIST: LazyLock<Vec<(&str, &str)>> =
        LazyLock::new(|| TABLE.iter().map(|e| (e.1, e.2)).collect());
    &LIST
}

// ----- the commands of the editors ----------------------------------------------------------
//
// The built-in editor and the hex editor have keys of their own, so that they may use the
// ones of the panels (Ctrl+S, F3, Ctrl+H...) as well. Their commands are in the table of the
// Hotkeys page under their names (`ed_Find`, `hx_GoTo`), and each window has a map of its own.

const EDITOR_PREFIX: &str = "ed_";
const HEX_PREFIX: &str = "hx_";

struct Group {
    /// Name, default keys.
    defaults: Vec<(&'static str, &'static str)>,
    /// Name, label.
    labels: Vec<(&'static str, &'static str)>,
}

fn group(defs: Vec<(&'static str, &'static str, &'static str)>) -> Group {
    Group {
        defaults: defs.iter().map(|d| (d.0, d.1)).collect(),
        labels: defs.iter().map(|d| (d.0, d.2)).collect(),
    }
}

static EDITOR: LazyLock<Group> = LazyLock::new(|| group(crate::editor::key_defs()));
static HEX: LazyLock<Group> = LazyLock::new(|| group(crate::hexedit::key_defs()));

/// The commands of all windows, in the order of the Hotkeys page: the panels, the editor,
/// the hex editor.
pub fn all_defaults() -> &'static Defaults {
    static LIST: LazyLock<Vec<(&str, &str)>> = LazyLock::new(|| {
        let mut all = defaults().to_vec();
        all.extend(&EDITOR.defaults);
        all.extend(&HEX.defaults);
        all
    });
    &LIST
}

/// The commands whose keys must differ from each other, for the command `name`: those of
/// its own window.
pub fn scope_defaults(name: &str) -> &'static Defaults {
    if name.starts_with(EDITOR_PREFIX) {
        &EDITOR.defaults
    } else if name.starts_with(HEX_PREFIX) {
        &HEX.defaults
    } else {
        defaults()
    }
}

/// The keys of the two editors, as Options has them.
struct EditorMaps {
    editor: Keymap,
    hex: Keymap,
}

static MAPS: RwLock<Option<EditorMaps>> = RwLock::new(None);

/// Takes the keys of the editors over from the settings. Open windows use them at once.
pub fn set_editor_keys(own: &Hotkeys) {
    let maps = EditorMaps {
        editor: Keymap::new(&EDITOR.defaults, own),
        hex: Keymap::new(&HEX.defaults, own),
    };
    if let Ok(mut slot) = MAPS.write() {
        *slot = Some(maps);
    }
}

fn with_maps<T>(f: impl FnOnce(&EditorMaps) -> T) -> T {
    if let Ok(slot) = MAPS.read()
        && let Some(maps) = slot.as_ref()
    {
        return f(maps);
    }
    // Before the settings are known: the defaults.
    f(&EditorMaps {
        editor: Keymap::new(&EDITOR.defaults, &Hotkeys::default()),
        hex: Keymap::new(&HEX.defaults, &Hotkeys::default()),
    })
}

/// What a key does in the editor.
pub fn editor_find(chord: Chord) -> Found {
    with_maps(|m| m.editor.find(chord))
}

/// What a key does in the hex editor.
pub fn hex_find(chord: Chord) -> Found {
    with_maps(|m| m.hex.find(chord))
}

fn keys_text(keys: &[Chord]) -> String {
    let keys: Vec<String> = keys.iter().map(Chord::to_string).collect();
    keys.join(", ")
}

/// The keys of an editor command, for its menu and hints; empty: none.
pub fn editor_keys_text(name: &str) -> String {
    with_maps(|m| keys_text(m.editor.keys(name)))
}

/// The rows of Help, Keyboard Shortcuts: area, keys, what they do. One for each command that
/// has keys now, from the keys of the user.
pub fn help_rows(panels: &Keymap, own: &Hotkeys) -> Vec<(String, String, String)> {
    let editor = Keymap::new(&EDITOR.defaults, own);
    let hex = Keymap::new(&HEX.defaults, own);
    let mut rows: Vec<(String, String, String)> = Vec::new();
    let mut last = "";
    for (name, _) in all_defaults() {
        let (area, map) = if name.starts_with(EDITOR_PREFIX) {
            ("Editor", &editor)
        } else if name.starts_with(HEX_PREFIX) {
            ("Hex editor", &hex)
        } else {
            ("Panels", panels)
        };
        let keys: Vec<String> = map.keys(name).iter().map(Chord::to_string).collect();
        if keys.is_empty() {
            continue;
        }
        let action = label(name);
        let action = action.split_once(": ").filter(|_| area != "Panels");
        let action = action.map_or_else(|| label(name), |a| a.1.to_string());
        let shown = if area == last { "" } else { area };
        last = area;
        rows.push((shown.to_string(), keys.join(" / "), action));
    }
    rows
}

/// A command as the user reads it.
pub fn label(name: &str) -> String {
    for (prefix, group, area) in [
        (EDITOR_PREFIX, &EDITOR, "Editor"),
        (HEX_PREFIX, &HEX, "Hex editor"),
    ] {
        if name.starts_with(prefix) {
            let label = group.labels.iter().find(|l| l.0 == name);
            return format!("{area}: {}", label.map_or("", |l| l.1));
        }
    }
    match internal(name) {
        Some(M(cmd)) => menu::label(cmd),
        // The button has no room for the space.
        Some(K(BarAction::NewFolder)) => "New Folder".to_string(),
        Some(K(action)) => {
            let button = BUTTONS.iter().find(|b| b.1 == action);
            let text = button.map_or("", |b| b.0);
            text.to_string()
        }
        Some(L(cmd)) => list_label(cmd).to_string(),
        None => String::new(),
    }
}

fn list_label(cmd: ListCmd) -> &'static str {
    match cmd {
        ListCmd::NewFile => "New File",
        ListCmd::Rename => "Rename",
        ListCmd::DeletePermanently => "Delete Permanently",
        ListCmd::ParentFolder => "Parent Folder",
        ListCmd::RootFolder => "Root Folder",
        ListCmd::OpenAsArchive => "Open as Archive",
        ListCmd::LeftDrives => "Left Drive Menu",
        ListCmd::RightDrives => "Right Drive Menu",
        ListCmd::NextTab => "Next Tab",
        ListCmd::PrevTab => "Previous Tab",
        ListCmd::QuickFilter => "Quick Filter",
        ListCmd::FolderSizes => "Calculate All Folder Sizes",
        ListCmd::ContextMenu => "Context Menu",
        ListCmd::NameToCmdLine => "Name to Command Line",
        ListCmd::PathToCmdLine => "Path to Command Line",
        ListCmd::CmdHistory => "Command Line History",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_core::hotkeys::{Chord, Found, Hotkeys, Keymap};

    #[test]
    fn every_default_key_can_be_assigned_and_is_there_once() {
        let mut seen = Vec::new();
        for (name, keys) in defaults() {
            for text in keys.split(" | ").filter(|t| !t.is_empty()) {
                let chord = Chord::parse(text).unwrap_or_else(|| panic!("{name}: {text}"));
                assert_eq!(chord.to_string(), text);
                assert_eq!(chord.refusal(), None, "{name}: {text}");
                assert!(!seen.contains(&chord), "{text} twice");
                seen.push(chord);
            }
        }
    }

    #[test]
    fn every_command_has_a_name_and_a_label() {
        let names: Vec<&str> = defaults().iter().map(|d| d.0).collect();
        for (at, name) in names.iter().enumerate() {
            assert!(!names[..at].contains(name), "{name} twice");
            let what = internal(name).unwrap_or_else(|| panic!("{name}"));
            assert_eq!(name_of(what), *name);
            let label = label(name);
            assert!(!label.is_empty(), "{name}");
            assert!(
                !label.contains(['&', '\t']) && !label.ends_with("..."),
                "{label}"
            );
        }
        for cmd in crate::menu::ALL {
            assert!(names.contains(&name_of(Internal::Menu(cmd))), "{cmd:?}");
        }
        for (_, action) in crate::cmdbar::BUTTONS {
            assert!(
                names.contains(&name_of(Internal::Key(action))),
                "{action:?}"
            );
        }
        assert_eq!(label("cm_PackFiles"), "Pack");
        assert_eq!(label("cm_Copy"), "Copy");
        assert_eq!(label("cm_MkDir"), "New Folder");
        assert_eq!(label("cm_GoToRoot"), "Root Folder");
    }

    #[test]
    fn the_keys_of_the_readme() {
        let map = Keymap::new(defaults(), &Hotkeys::default());
        for (key, name) in [
            ("Ctrl+PgUp", "cm_GoToParent"),
            ("Ctrl+PgDn", "cm_OpenAsArchive"),
            ("Ctrl+\\", "cm_GoToRoot"),
            ("Alt+Left", "cm_GotoPreviousDir"),
            ("Alt+Right", "cm_GotoNextDir"),
            ("Alt+F1", "cm_LeftOpenDrives"),
            ("Alt+F2", "cm_RightOpenDrives"),
            ("F3", "cm_List"),
            ("F4", "cm_Edit"),
            ("Shift+F4", "cm_EditNewFile"),
            ("F5", "cm_Copy"),
            ("Alt+F5", "cm_PackFiles"),
            ("Ctrl+M", "cm_MultiRenameFiles"),
            ("F6", "cm_RenMov"),
            ("Shift+F6", "cm_RenameOnly"),
            ("F7", "cm_MkDir"),
            ("F8", "cm_Delete"),
            ("Del", "cm_Delete"),
            ("Shift+Del", "cm_DeletePermanently"),
            ("Shift+F8", "cm_DeletePermanently"),
            ("Ctrl+C", "cm_CopyToClipboard"),
            ("Ctrl+X", "cm_CutToClipboard"),
            ("Ctrl+V", "cm_PasteFromClipboard"),
            ("F11", "cm_ExecuteDOS"),
            ("F12", "cm_PowerShell"),
            ("Alt+F7", "cm_SearchFor"),
            ("Shift+F10", "cm_ContextMenu"),
            ("Menu", "cm_ContextMenu"),
            ("Alt+Enter", "cm_VersionInfo"),
            ("Num +", "cm_SpreadSelection"),
            ("Num -", "cm_ShrinkSelection"),
            ("Num *", "cm_ExchangeSelection"),
            ("Ctrl+A", "cm_SelectAll"),
            ("Ctrl+Num +", "cm_SelectAll"),
            ("Ctrl+Num -", "cm_ClearAll"),
            ("Alt+Num +", "cm_SelectCurrentExtension"),
            ("Ctrl+S", "cm_QuickFilter"),
            ("Ctrl+F3", "cm_SrcByName"),
            ("Ctrl+F4", "cm_SrcByExt"),
            ("Ctrl+F5", "cm_SrcByDateTime"),
            ("Ctrl+F6", "cm_SrcBySize"),
            ("Ctrl+H", "cm_SwitchHidSys"),
            ("Ctrl+R", "cm_RereadSource"),
            ("Ctrl+L", "cm_GetFileSpace"),
            ("Alt+Shift+Enter", "cm_CountDirContent"),
            ("Shift+F2", "cm_CompareDirs"),
            ("Ctrl+Shift+F2", "cm_FileSync"),
            ("Ctrl+Shift+F3", "cm_CompareFilesByContent"),
            ("Ctrl+U", "cm_Exchange"),
            ("Ctrl+T", "cm_OpenNewTab"),
            ("Ctrl+W", "cm_CloseCurrentTab"),
            ("Ctrl+Tab", "cm_SwitchToNextTab"),
            ("Ctrl+Shift+Tab", "cm_SwitchToPreviousTab"),
            ("Ctrl+Enter", "cm_AddFilenameToCmdline"),
            ("Ctrl+Shift+Enter", "cm_AddPathAndFilenameToCmdline"),
            ("Ctrl+Down", "cm_ShowCmdLineHistory"),
            ("Ctrl+,", "cm_Config"),
            ("F1", "cm_About"),
        ] {
            assert_eq!(
                map.find(Chord::parse(key).unwrap()),
                Found::Command(name),
                "{key}"
            );
        }
    }

    #[test]
    fn each_window_has_keys_of_its_own() {
        let names: Vec<&str> = all_defaults().iter().map(|d| d.0).collect();
        for (i, n) in names.iter().enumerate() {
            assert!(!names[i + 1..].contains(n), "{n} twice");
            assert!(!label(n).is_empty(), "{n} has no label");
        }
        let c = |s: &str| Chord::parse(s).unwrap();
        let own = Hotkeys::default();
        let panels = Keymap::new(scope_defaults("cm_Copy"), &own);
        let editor = Keymap::new(scope_defaults("ed_Save"), &own);
        let hex = Keymap::new(scope_defaults("hx_Save"), &own);
        // Ctrl+S: Quick filter in the panels, Save in both editors.
        assert_eq!(panels.find(c("Ctrl+S")), Found::Command("cm_QuickFilter"));
        assert_eq!(editor.find(c("Ctrl+S")), Found::Command("ed_Save"));
        assert_eq!(hex.find(c("Ctrl+S")), Found::Command("hx_Save"));
    }

    #[test]
    fn a_key_given_in_the_editor_is_taken_from_the_editor_only() {
        let c = |s: &str| Chord::parse(s).unwrap();
        let mut own = Hotkeys::default();
        own.assign(scope_defaults("ed_Find"), "ed_Find", c("Ctrl+D"));
        let editor = Keymap::new(scope_defaults("ed_Find"), &own);
        assert_eq!(editor.find(c("Ctrl+D")), Found::Command("ed_Find"));
        assert!(
            editor.keys("ed_Duplicate").is_empty(),
            "taken from the line command"
        );
        // The panels, the hex editor and their keys are as they were.
        let panels = Keymap::new(defaults(), &own);
        assert_eq!(panels.find(c("Ctrl+L")), Found::Command("cm_GetFileSpace"));
        let hex = Keymap::new(scope_defaults("hx_Find"), &own);
        assert_eq!(hex.find(c("Ctrl+F")), Found::Command("hx_Find"));
        // It is kept in the settings file and read back.
        let mut ini = sc_core::ini::Ini::new();
        own.write(&mut ini);
        let back = Hotkeys::read(&ini);
        assert_eq!(
            Keymap::new(scope_defaults("ed_Find"), &back).find(c("Ctrl+D")),
            Found::Command("ed_Find")
        );
    }
}
