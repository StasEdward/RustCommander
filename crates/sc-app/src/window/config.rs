//! The settings the user edits in a window: reading them out of the settings, and what the
//! main window does when they change.

use super::*;
use crate::config_dialog::{self, Changes, Values};

impl MainWindow {
    /// Ctrl+, : the configuration window. Apply and OK come back through `apply_settings`
    /// while it is open.
    pub(super) fn show_settings(&self) {
        let mut apply = |new: &Values| {
            self.apply_settings(new);
            self.dialog_colors()
        };
        let section = config_dialog::show(
            self.hwnd(),
            &self.dark,
            self.dialog_colors(),
            self.settings_values(),
            self.config_section.get(),
            &mut apply,
        );
        self.config_section.set(section);
    }

    /// The settings as the window shows them.
    fn settings_values(&self) -> Values {
        let s = self.settings.borrow();
        Values {
            theme_mode: s.theme_mode,
            undocumented_dark_mode: s.undocumented_dark_mode,
            editor: s.editor.clone(),
            adb: s.adb.clone(),
            show_hidden: s.show_hidden,
            show_system: s.show_system,
            special_folder_icons: s.special_folder_icons,
            ext_after_name: s.ext_after_name,
            check_updates: s.update.check_at_startup,
            show_button_bar: s.show_button_bar,
            fonts: s.fonts.clone(),
            colors: s.colors.clone(),
            hotkeys: s.hotkeys.clone(),
        }
    }

    /// Takes `new` over into the settings and redoes what the differences ask for.
    fn apply_settings(&self, new: &Values) {
        let changes = Changes::between(&self.settings_values(), new);
        if !changes.any {
            return;
        }
        {
            let mut s = self.settings.borrow_mut();
            s.theme_mode = new.theme_mode;
            s.undocumented_dark_mode = new.undocumented_dark_mode;
            s.editor = new.editor.clone();
            s.adb = new.adb.clone();
            s.show_hidden = new.show_hidden;
            s.show_system = new.show_system;
            s.special_folder_icons = new.special_folder_icons;
            s.ext_after_name = new.ext_after_name;
            s.update.check_at_startup = new.check_updates;
            s.fonts = new.fonts.clone();
            s.colors = new.colors.clone();
            s.hotkeys = new.hotkeys.clone();
        }
        if changes.theme || changes.look {
            self.refresh_theme(true);
            self.invalidate_chrome(0);
            self.invalidate_chrome(1);
        }
        if changes.hide_attrs {
            self.apply_hide_attrs();
        }
        if changes.icons {
            for panel in &self.panels {
                listview::invalidate(panel.list());
            }
        }
        if changes.ext_after_name {
            let dpi = self.theme.borrow().column_dpi;
            for panel in &self.panels {
                listview::fit_columns(panel.list(), dpi, new.ext_after_name);
                listview::invalidate(panel.list());
                listview::invalidate_header(panel.list());
            }
        }
        if changes.hotkeys {
            self.hotkeys_changed();
        }
        if changes.button_bar {
            self.set_bar_shown(new.show_button_bar);
        }
        self.save_settings_soon(); // a failure is shown when it is known
    }
}
