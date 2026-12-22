//! The configuration window: what it edits, what a change of it makes the main window redo,
//! and its sections. The window itself is in `frame`, its pages in `pages`.

mod color_page;
mod font_page;
mod frame;
mod hotkey_page;
mod pages;

pub use frame::show;

use sc_core::hotkeys::Hotkeys;
use sc_core::settings::{Colors, DEFAULT_EDITOR, Fonts, ThemeMode};

/// What the configuration window edits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Values {
    pub theme_mode: ThemeMode,
    pub undocumented_dark_mode: bool,
    pub editor: String,
    pub adb: String,
    pub show_hidden: bool,
    pub show_system: bool,
    pub special_folder_icons: bool,
    pub ext_after_name: bool,
    pub check_updates: bool,
    pub show_button_bar: bool,
    pub fonts: Fonts,
    pub colors: Colors,
    pub hotkeys: Hotkeys,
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
    /// Fonts or colors: everything is painted anew and the panels are laid out anew.
    pub look: bool,
    /// Keys of commands: the panels, the menus and the bottom row take them over.
    pub hotkeys: bool,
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
            look: old.fonts != new.fonts || old.colors != new.colors,
            hotkeys: old.hotkeys != new.hotkeys,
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

/// A row of the list on the left of the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Section {
    #[default]
    Layout,
    Display,
    Font,
    Color,
    Operation,
    EditView,
    Hotkeys,
    Updates,
}

/// The sections in the order of the list.
pub const SECTIONS: [Section; 8] = [
    Section::Layout,
    Section::Display,
    Section::Font,
    Section::Color,
    Section::Operation,
    Section::EditView,
    Section::Hotkeys,
    Section::Updates,
];

impl Section {
    pub fn title(self) -> &'static str {
        match self {
            Section::Layout => "Layout",
            Section::Display => "Display",
            Section::Font => "Font",
            Section::Color => "Color",
            Section::Operation => "Operation",
            Section::EditView => "Edit/View",
            Section::Hotkeys => "Hotkeys",
            Section::Updates => "Updates",
        }
    }

    /// How deep the section is in the list: 1 under the section above it, else 0.
    pub fn indent(self) -> i32 {
        match self {
            Section::Font | Section::Color | Section::EditView => 1,
            _ => 0,
        }
    }

    /// The section whose page is shown for this one: a heading without a page of its own
    /// shows that of its first sub-section.
    pub fn page(self) -> Section {
        match self {
            Section::Operation => Section::EditView,
            other => other,
        }
    }
}

/// What the main window was last told to apply.
struct Applied(Values);

impl Applied {
    /// `now` if it differs from what is applied, which it then becomes.
    fn take(&mut self, now: Values) -> Option<Values> {
        if self.0 == now {
            return None;
        }
        self.0 = now.clone();
        Some(now)
    }
}

#[cfg(test)]
mod tests {
    use super::pages::PAGES;
    use super::*;
    use crate::commands;
    use sc_core::hotkeys::Chord;
    use sc_core::settings::FontSpec;

    fn base() -> Values {
        Values {
            theme_mode: ThemeMode::System,
            undocumented_dark_mode: true,
            editor: "notepad.exe".into(),
            adb: String::new(),
            show_hidden: false,
            show_system: false,
            special_folder_icons: false,
            ext_after_name: false,
            check_updates: true,
            show_button_bar: true,
            fonts: Fonts::default(),
            colors: Colors::default(),
            hotkeys: Hotkeys::default(),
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
        let look = only(Changes { look: true, ..none });
        assert_eq!(with(|v| v.fonts.list = FontSpec::parse("Arial,12")), look);
        assert_eq!(with(|v| v.colors.dark = vec![("Marked", 1)]), look);
        let keys = only(Changes {
            hotkeys: true,
            ..none
        });
        let f9 = Chord::parse("F9").unwrap();
        let mut v = base();
        v.hotkeys.assign(commands::defaults(), "cm_Copy", f9);
        assert_eq!(Changes::between(&b, &v), keys);
        // Saved, nothing to redraw.
        let saved_only: [fn(&mut Values); 4] = [
            |v| v.editor = "x".into(),
            |v| v.adb = "x".into(),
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
    #[test]
    fn sections_in_list_order() {
        let titles: Vec<_> = SECTIONS.iter().map(|s| s.title()).collect();
        assert_eq!(
            titles,
            [
                "Layout",
                "Display",
                "Font",
                "Color",
                "Operation",
                "Edit/View",
                "Hotkeys",
                "Updates"
            ]
        );
        let indents: Vec<_> = SECTIONS.iter().map(|s| s.indent()).collect();
        assert_eq!(indents, [0, 0, 1, 1, 0, 1, 0, 0]);
        assert_eq!(Section::default(), Section::Layout);
    }

    #[test]
    fn a_heading_shows_its_first_page() {
        assert_eq!(Section::Operation.page(), Section::EditView);
        for s in SECTIONS {
            if s != Section::Operation {
                assert_eq!(s.page(), s);
            }
            // Whatever is chosen, exactly one page is shown: no key lands on nothing.
            let shown = PAGES.iter().filter(|p| p.section == s.page()).count();
            assert_eq!(shown, 1, "{s:?}");
        }
        assert_eq!(PAGES.len(), 7);
    }

    #[test]
    fn apply_then_ok_applies_once() {
        let mut a = Applied(base());
        assert_eq!(a.take(base()), None, "nothing changed");
        let mut v = base();
        v.show_hidden = true;
        assert_eq!(a.take(v.clone()), Some(v.clone()), "Apply");
        assert_eq!(a.take(v.clone()), None, "OK after it: not again");
        assert_eq!(a.take(base()), Some(base()), "changed back: applied again");
    }

    #[test]
    fn a_page_names_only_controls_it_has() {
        for p in PAGES {
            let mut ids: Vec<i32> = (p.items)().iter().map(|i| i.2).collect();
            for (check, label) in p.checks {
                assert!(ids.contains(check) && ids.contains(label), "{check}");
            }
            for (id, _) in p.themed {
                assert!(ids.contains(id), "{id}");
            }
            let count = ids.len();
            ids.sort();
            ids.dedup();
            assert_eq!(ids.len(), count, "{:?}: an id twice", p.section);
        }
    }

    #[test]
    fn every_value_is_on_a_page() {
        // Each id the smoke test drives belongs to one page.
        let ids = |s: Section| -> Vec<i32> {
            let p = PAGES.iter().find(|p| p.section == s).unwrap();
            (p.items)().iter().map(|i| i.2).collect()
        };
        assert!(ids(Section::Layout).contains(&710));
        for id in [720, 721, 722, 723] {
            assert!(ids(Section::Display).contains(&id), "{id}");
        }
        for id in [730, 731] {
            assert!(ids(Section::Color).contains(&id), "{id}");
        }
        for id in [761, 762, 764, 765] {
            assert!(ids(Section::Font).contains(&id), "{id}");
        }
        for id in [732, 733].into_iter().chain(770..=778) {
            assert!(ids(Section::Color).contains(&id), "{id}");
        }
        assert!(ids(Section::EditView).contains(&740));
        for id in 780..=785 {
            assert!(ids(Section::Hotkeys).contains(&id), "{id}");
        }
        assert!(ids(Section::Updates).contains(&750));
    }
}
