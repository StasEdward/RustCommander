//! The configuration window: what it edits and what a change of it makes the main window
//! redo.

use sc_core::settings::{DEFAULT_EDITOR, ThemeMode};

/// What the configuration window edits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Values {
    pub theme_mode: ThemeMode,
    pub undocumented_dark_mode: bool,
    pub editor: String,
    pub show_hidden: bool,
    pub show_system: bool,
    pub special_folder_icons: bool,
    pub ext_after_name: bool,
    pub check_updates: bool,
    pub show_button_bar: bool,
}

/// What the main window has to redo after a change of values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// The theme mode: everything is painted anew.
    pub theme: bool,
    /// Hidden or system files shown or not: the panels are read anew.
    pub hide_attrs: bool,
    /// Icons of special folders: the lists are painted anew.
    pub icons: bool,
    /// Extensions after the name or in their column: the columns are fitted anew.
    pub ext_after_name: bool,
    /// The button bar shown or not: the window is laid out anew.
    pub button_bar: bool,
    /// Anything at all: the settings are saved.
    pub any: bool,
}

impl Changes {
    pub fn between(old: &Values, new: &Values) -> Changes {
        Changes {
            theme: old.theme_mode != new.theme_mode,
            hide_attrs: (old.show_hidden, old.show_system) != (new.show_hidden, new.show_system),
            icons: old.special_folder_icons != new.special_folder_icons,
            ext_after_name: old.ext_after_name != new.ext_after_name,
            button_bar: old.show_button_bar != new.show_button_bar,
            any: old != new,
        }
    }
}

/// The editor as typed: trimmed, and the default one when nothing is left.
pub fn editor_from(typed: &str) -> String {
    match typed.trim() {
        "" => DEFAULT_EDITOR.to_string(),
        editor => editor.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_core::settings::ThemeMode;

    fn base() -> Values {
        Values {
            theme_mode: ThemeMode::System,
            undocumented_dark_mode: true,
            editor: "notepad.exe".into(),
            show_hidden: false,
            show_system: false,
            special_folder_icons: false,
            ext_after_name: false,
            check_updates: true,
            show_button_bar: true,
        }
    }

    #[test]
    fn changes_name_what_to_redo() {
        let b = base();
        let with = |f: fn(&mut Values)| {
            let mut v = base();
            f(&mut v);
            Changes::between(&b, &v)
        };
        let only = |c: Changes| Changes { any: true, ..c };
        let none = Changes::default();
        assert_eq!(Changes::between(&b, &b), none);
        assert_eq!(
            with(|v| v.theme_mode = ThemeMode::Dark),
            only(Changes {
                theme: true,
                ..none
            })
        );
        assert_eq!(
            with(|v| v.show_hidden = true),
            only(Changes {
                hide_attrs: true,
                ..none
            })
        );
        assert_eq!(
            with(|v| v.show_system = true),
            only(Changes {
                hide_attrs: true,
                ..none
            })
        );
        assert_eq!(
            with(|v| v.special_folder_icons = true),
            only(Changes {
                icons: true,
                ..none
            })
        );
        assert_eq!(
            with(|v| v.ext_after_name = true),
            only(Changes {
                ext_after_name: true,
                ..none
            })
        );
        assert_eq!(
            with(|v| v.show_button_bar = false),
            only(Changes {
                button_bar: true,
                ..none
            })
        );
        // Saved, nothing to redraw.
        let saved_only: [fn(&mut Values); 3] = [
            |v| v.editor = "x".into(),
            |v| v.undocumented_dark_mode = false,
            |v| v.check_updates = false,
        ];
        for f in saved_only {
            assert_eq!(with(f), only(none));
        }
    }

    #[test]
    fn an_empty_editor_is_the_default_one() {
        assert_eq!(editor_from("  "), sc_core::settings::DEFAULT_EDITOR);
        assert_eq!(editor_from(""), sc_core::settings::DEFAULT_EDITOR);
        assert_eq!(editor_from(" code.exe -w "), "code.exe -w");
    }
}
