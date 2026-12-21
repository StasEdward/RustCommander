# Configuration Window Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Configuration > Options... (Ctrl+,) opens a *Configuration* window with a list of
sections on the left, the page of the chosen section on the right and OK / Cancel / Apply,
holding the nine options the settings dialog has today.

**Architecture:** `config_dialog.rs` holds the model (the values, what a change has to redo,
the sections) and the frame: a modal dialog with an owner-drawn list box, a title strip and
the buttons. Each page is a child dialog made from its own template; the frame knows a page
only through a `Page` entry (its controls, how to show values, how to read them back).
Applying moves out of `MainWindow::show_settings` into `MainWindow::apply_settings` in a new
`window/config.rs`, which both Apply and OK reach through a callback.

**Tech Stack:** Rust 2024, `windows` 0.101 (dialog manager, GDI). No new dependency.

**Spec:** `docs/superpowers/specs/2026-12-21-configuration-window-design.md`

## Global Constraints

- No new option and no change to what an option does, to its default, or to
  `RustCommander.ini`: keys and sections stay as `sc-core/src/settings.rs` has them.
- Texts exactly as in the spec's section table. Window title `Configuration`. Buttons `OK`,
  `Cancel`, `Apply`. The menu item stays `&Options...\tCtrl+,`.
- Sections in list order: Layout, Display, Color (indented), Operation, Edit/View (indented),
  Updates. Operation has no page: it shows Edit/View's.
- A section with nothing on it is not listed: no Font or Hotkeys entry.
- Every window procedure runs under `crate::crash::guard`; every `unsafe` block has a
  `SAFETY` comment; `powershell -File scripts\check.ps1` (clippy `-D warnings`, all tests)
  passes after every task.
- No reference to the dialog's state is alive across a call that can send the dialog
  messages or run the apply callback (the rule `server_dialog.rs` states at `with`).
- `window.rs` does not grow: what the main window needs goes into `window/config.rs`.
- UI text, comments and docs in English, in the existing comment style.

## Review Focus

- Apply, then OK or Cancel with nothing changed since: the values are applied once, not
  again on OK, and Cancel does not take them back (Task 2 test `apply_then_ok_applies_once`).
- The editor field emptied or left as spaces: it becomes the default editor, the field
  shows that after Apply, and Apply goes disabled instead of staying enabled for ever
  (Task 1 test `an_empty_editor_is_the_default_one`, Task 2 step 6, Task 3 smoke check).
- Up / Down through the list across the Operation heading: no key is swallowed and none
  bounces back; the heading keeps the highlight and shows Edit/View's page (Task 2 test
  `a_heading_shows_its_first_page`, Task 3 smoke check).
- Apply pressed with the keyboard: the focus does not stay on the now disabled button,
  where Tab and Enter would be dead (Task 2 step 6, manual check in Task 3).
- Apply that changes the theme while the window is open: the window, its list and the page
  shown repaint in the new theme, dark to light too, and no brush in use is deleted
  (Task 2 step 7, Task 3 smoke check that the window still answers, manual look).

---

### Task 1: The values and applying them, apart from the dialog

A refactoring with the old dialog still in place: after it the app behaves as before.

**Files:**
- Create: `crates/sc-app/src/config_dialog.rs`
- Create: `crates/sc-app/src/window/config.rs`
- Modify: `crates/sc-app/src/main.rs` (`mod config_dialog;`), `crates/sc-app/src/window.rs`
  (`mod config;`, `show_settings` moves out), `crates/sc-app/src/window/bar.rs`,
  `crates/sc-app/src/dialog.rs` (uses `config_dialog::Values`, `editor_from`)

**Interfaces:**
- Produces, in `config_dialog.rs`:
  ```rust
  /// What the configuration window edits. Replaces `dialog::SettingsValues`.
  #[derive(Clone, Debug, PartialEq, Eq)]
  pub struct Values {
      pub theme_mode: sc_core::settings::ThemeMode,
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
      pub theme: bool,          // theme_mode
      pub hide_attrs: bool,     // show_hidden or show_system
      pub icons: bool,          // special_folder_icons
      pub ext_after_name: bool,
      pub button_bar: bool,     // show_button_bar
      pub any: bool,            // anything at all: save the settings
  }
  impl Changes { pub fn between(old: &Values, new: &Values) -> Changes }
  /// The editor as typed: trimmed, and the default one when nothing is left.
  pub fn editor_from(typed: &str) -> String
  ```
- Produces, in `window/config.rs` (`use super::*;`, as `window/updates.rs` does):
  ```rust
  impl MainWindow {
      pub(super) fn show_settings(&self);
      fn settings_values(&self) -> config_dialog::Values;
      fn apply_settings(&self, new: &config_dialog::Values);
  }
  ```
- Produces, in `window/bar.rs`: `pub(super) fn set_bar_shown(&self, shown: bool)`;
  `toggle_bar` becomes a call of it.

- [ ] **Step 1: Write the failing tests** in `config_dialog.rs`

```rust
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
    let with = |f: fn(&mut Values)| { let mut v = base(); f(&mut v); Changes::between(&b, &v) };
    let only = |c: Changes| Changes { any: true, ..c };
    assert_eq!(Changes::between(&b, &b), Changes::default());
    assert_eq!(with(|v| v.theme_mode = ThemeMode::Dark), only(Changes { theme: true, ..Default::default() }));
    assert_eq!(with(|v| v.show_hidden = true), only(Changes { hide_attrs: true, ..Default::default() }));
    assert_eq!(with(|v| v.show_system = true), only(Changes { hide_attrs: true, ..Default::default() }));
    assert_eq!(with(|v| v.special_folder_icons = true), only(Changes { icons: true, ..Default::default() }));
    assert_eq!(with(|v| v.ext_after_name = true), only(Changes { ext_after_name: true, ..Default::default() }));
    assert_eq!(with(|v| v.show_button_bar = false), only(Changes { button_bar: true, ..Default::default() }));
    // Saved, nothing to redraw.
    for f in [(|v| v.editor = "x".into()) as fn(&mut Values), |v| v.undocumented_dark_mode = false, |v| v.check_updates = false] {
        assert_eq!(with(f), only(Changes::default()));
    }
}

#[test]
fn an_empty_editor_is_the_default_one() {
    assert_eq!(editor_from("  "), sc_core::settings::DEFAULT_EDITOR);
    assert_eq!(editor_from(""), sc_core::settings::DEFAULT_EDITOR);
    assert_eq!(editor_from(" code.exe -w "), "code.exe -w");
}
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p sc-app config_dialog`
Expected: does not compile (`Values`, `Changes`, `editor_from` not found).

- [ ] **Step 3: Implement `Values`, `Changes::between` and `editor_from`**; delete
  `dialog::SettingsValues` and make the old `dialog::settings` take and return
  `config_dialog::Values` (it carries `show_button_bar` through unchanged and builds the
  editor with `editor_from`).

- [ ] **Step 4: Move applying into `window/config.rs`.** `settings_values` reads the nine
  fields from `self.settings`. `apply_settings` computes
  `Changes::between(&self.settings_values(), new)`, returns when `!any`, writes the fields
  and then does for each flag what `show_settings` does today, in today's order: `theme` →
  `refresh_theme(true)` and `invalidate_chrome(0)`, `(1)`; `hide_attrs` →
  `apply_hide_attrs()`; `icons` → `listview::invalidate` of both lists; `ext_after_name` →
  `fit_columns`, `invalidate`, `invalidate_header` of both lists; `button_bar` →
  `set_bar_shown(new.show_button_bar)`; last `save_settings_soon()`. The Show menu needs
  nothing: its check marks are read from the settings each time the menu opens. `show_settings` runs
  the old dialog and calls `apply_settings` with what it returns. No `RefCell` borrow of
  `self.settings` is held while an effect runs.

- [ ] **Step 5: Run all checks**

Run: `powershell -File scripts\check.ps1`
Expected: `clippy exit: 0`, `test exit: 0`, no `FAILED`.

- [ ] **Step 6: Commit**

```bash
git add crates/sc-app/src
git commit -m "refactor(settings): values and applying them apart from the dialog"
```

---

### Task 2: The configuration window

**Files:**
- Modify: `crates/sc-app/src/config_dialog.rs` (sections, pages, frame)
- Modify: `crates/sc-app/src/dialog.rs` (child template; the old settings dialog, its ids and
  `settings_template` are removed), `crates/sc-app/src/server_dialog.rs` (uses the shared
  `LISTBOX`), `crates/sc-app/src/window/config.rs`, `crates/sc-app/src/window.rs` (one field)

**Interfaces:**
- Consumes: `Values`, `Changes`, `editor_from`, `MainWindow::apply_settings`,
  `MainWindow::settings_values` (Task 1); `dialog::{template, TemplateItem, item_hwnd,
  set_item_text, DialogColors, BUTTON, EDIT, STATIC, COMBO, SS_NOTIFY}`;
  `copy_dialog::{text_of, theme_control}`; `server_dialog.rs` as the model for the list.
- Produces, in `dialog.rs`:
  ```rust
  pub(crate) const LISTBOX: u16 = 0x0083; // moved from server_dialog.rs
  /// A page inside another dialog: WS_CHILD | DS_CONTROL | DS_SETFONT, Segoe UI 9, no
  /// caption, at (0, 0); the parent places it.
  pub(crate) fn child_template(size: (i16, i16), items: &[TemplateItem]) -> Vec<u32>;
  ```
  `DialogColors` also derives `PartialEq, Eq`.
- Produces, in `config_dialog.rs`:
  ```rust
  #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
  pub enum Section { #[default] Layout, Display, Color, Operation, EditView, Updates }
  pub const SECTIONS: [Section; 6]; // list order, as above
  impl Section {
      pub fn title(self) -> &'static str; // "Layout" "Display" "Color" "Operation" "Edit/View" "Updates"
      pub fn indent(self) -> i32;         // 1 for Color and EditView, else 0
      pub fn page(self) -> Section;       // Operation -> EditView, else self
  }
  /// What the main window was last told to apply.
  struct Applied(Values);
  impl Applied {
      /// `now` if it differs from what is applied, which it then becomes.
      fn take(&mut self, now: Values) -> Option<Values>;
  }
  /// One page: all the frame knows about it.
  struct Page {
      section: Section,
      items: fn() -> Vec<TemplateItem>,     // in the page's own dialog units
      init: fn(page: HWND),                 // label texts, combo entries: once
      load: fn(page: HWND, v: &Values),     // the values into the controls: repeatable
      store: fn(page: HWND, v: &mut Values),// the controls into the values
      checks: &'static [(i32, i32)],        // check box id, id of its clickable label
      themed: &'static [(i32, Kind)],       // controls that take a dark theme
  }
  enum Kind { Button, Field }               // DarkMode_Explorer, DarkMode_CFD
  const PAGES: [Page; 5];
  /// The modal window. `apply` is called for Apply and for OK when something differs from
  /// what is applied, and returns the colours to show in from then on. Returns the section
  /// the window was closed on.
  pub fn show(
      owner: HWND,
      dark: &DarkMode,
      colors: DialogColors,
      values: Values,
      start: Section,
      apply: &mut dyn FnMut(&Values) -> DialogColors,
  ) -> Section;
  ```
- Control ids (the smoke test of Task 3 uses them). Frame: list 700, title strip 701, page
  area 702 (an invisible static that marks where the pages go), Apply 703, `IDOK`,
  `IDCANCEL`. Layout page: box 710, label 711. Display: boxes 720 hidden, 721 system, 722
  special icons, 723 extension after name; labels 725 to 728. Color: theme combo 730, box
  731, labels 735 (`Theme:`) and 736, note 737. Edit/View: edit 740, label 745
  (`F4 editor:`), note 746. Updates: box 750, label 755.
- Sizes in dialog units: frame 380 x 205; list `[7, 7, 90, 170]`; title strip
  `[103, 7, 270, 12]` (centred text); page area `[103, 23, 270, 154]`; buttons 50 x 14 at
  y 184, x 209 OK (the default button: Enter), 263 Cancel, 317 Apply. On a page: rows 14 apart from y 7, a check box
  `[7, y, 10, 10]` with its label `[19, y + 1, 244, 10]`, a field label `[7, y + 2, 40, 10]`
  with its field at x 50, a note `[7, y, 256, 18]`.

- [ ] **Step 1: Write the failing tests** in `config_dialog.rs` (`base()` is Task 1's)

```rust
#[test]
fn sections_in_list_order() {
    let titles: Vec<_> = SECTIONS.iter().map(|s| s.title()).collect();
    assert_eq!(titles, ["Layout", "Display", "Color", "Operation", "Edit/View", "Updates"]);
    let indents: Vec<_> = SECTIONS.iter().map(|s| s.indent()).collect();
    assert_eq!(indents, [0, 0, 1, 0, 1, 0]);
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
        assert_eq!(PAGES.iter().filter(|p| p.section == s.page()).count(), 1, "{s:?}");
    }
    assert_eq!(PAGES.len(), 5);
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
fn every_value_is_on_a_page() {
    // Each id the smoke test drives belongs to one page's template.
    let ids = |s: Section| -> Vec<i32> {
        let p = PAGES.iter().find(|p| p.section == s).unwrap();
        (p.items)().iter().map(|i| i.2).collect()
    };
    assert!(ids(Section::Layout).contains(&710));
    for id in [720, 721, 722, 723] { assert!(ids(Section::Display).contains(&id)); }
    for id in [730, 731] { assert!(ids(Section::Color).contains(&id)); }
    assert!(ids(Section::EditView).contains(&740));
    assert!(ids(Section::Updates).contains(&750));
}
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p sc-app config_dialog`
Expected: does not compile (`Section`, `PAGES`, `Applied` not found).

- [ ] **Step 3: Implement `Section`, `Applied`, `Kind`, `Page` and the five `PAGES`**, with
  `child_template` and the shared `LISTBOX` in `dialog.rs`. Each page's `init` sets the
  texts of the spec's table; `load` and `store` are the lines of today's `WM_INITDIALOG` and
  `IDOK` for that page's controls (the theme combo lists `Same as Windows`, `Light`, `Dark`
  in that order; the editor goes through `editor_from`).

- [ ] **Step 4: Run the tests to see them pass**

Run: `cargo test -p sc-app config_dialog`
Expected: all `config_dialog::tests` pass.

- [ ] **Step 5: Implement the frame, `show`.** One dialog procedure for the frame and one
  shared by all pages, each under `crash::guard`.
  - Init: the pages are made with `CreateDialogIndirectParamW` as children of the frame,
    placed over the page area with `SetWindowPos`, `init` and `load` run on each, all hidden
    but `start.page()`'s. The list gets the six titles, the row height of
    `server_dialog.rs` (`ROW_HEIGHT` scaled by the window's DPI) and `start` selected. The
    focus goes to the list. Apply starts disabled.
  - The list is owner-drawn as in `server_dialog.rs::draw_item`, the text starting at
    `4 + 12 * indent` pixels at 96 DPI, scaled.
  - `LBN_SELCHANGE`: the chosen row keeps the highlight; the page of
    `SECTIONS[row].page()` is shown and the others hidden; the title strip shows that
    page's title.
  - The page procedure answers `WM_CTLCOLOR*` with the frame's colours and brushes, turns a
    click on a label of `checks` into a toggle of its box, and after any `BN_CLICKED`,
    `CBN_SELCHANGE` or `EN_CHANGE` of its controls sends the frame a private
    `WM_APP` message. On it the frame reads all pages (`store` into a clone of the applied
    values) and enables Apply when the result differs from the applied values. Nothing of
    this runs while the frame itself fills the controls.
  - `IDCANCEL` (Esc and the close box too) ends the dialog. The returned section is the
    highlighted row's in every case.

- [ ] **Step 6: Apply and OK.** Both read all pages and ask `Applied::take`. For `Some(v)`
  the callback runs with no state reference alive, and its colours are kept. After it every
  page is loaded again from the applied values (an emptied editor field shows the default
  editor), Apply is disabled, and if the focus was on Apply it moves to the list first. OK
  then ends the dialog; Apply leaves it open.

- [ ] **Step 7: Follow a theme change.** When the colours the callback returned differ from
  the ones in use: new brushes are made and the old ones deleted only after the state holds
  the new ones; the frame's and every page's themed controls and the list are themed anew
  (`theme_control` for dark; for light `allow_dark_for_window(h, false)` and
  `SetWindowTheme(h, None, None)`), `dark.apply_to_window(frame, is_dark)` redoes the
  title bar, and the frame is redrawn with all children (`RedrawWindow`,
  `RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN`).

- [ ] **Step 8: Wire it in.** `MainWindow` gets `config_section: Cell<config_dialog::Section>`
  (default). `show_settings` calls `config_dialog::show` with `self.settings_values()`,
  the remembered section and a callback that runs `self.apply_settings(v)` and returns
  `self.dialog_colors()`, then stores the section returned. The old dialog code leaves
  `dialog.rs`.

- [ ] **Step 9: Run all checks, then look at it**

Run: `powershell -File scripts\check.ps1`
Expected: `clippy exit: 0`, `test exit: 0`.

Run: `.\build.ps1 -Run`, press Ctrl+, and check by hand: every section shows its page;
Up / Down pass over Operation; Tab goes list, page, buttons; a click on a label toggles its
box; Theme to Light and Apply repaints the window and the app, back to Dark too; Apply with
the keyboard leaves the focus on the list.

- [ ] **Step 10: Commit**

```bash
git add crates/sc-app/src
git commit -m "feat(config): configuration window with sections in place of the settings dialog"
```

---

### Task 3: Smoke test and README

**Files:**
- Create: `scripts/smoke_config.ps1`
- Modify: `scripts/smoke_all.ps1` (add `smoke_config` to `$Names`), `README.md`

**Interfaces:**
- Consumes: the control ids of Task 2; menu command `Cmd::Options` (its number is its
  place in `menu.rs`'s `Cmd` enum, counted from `Attributes = 1000`); INI keys
  `[Theme] Mode`, `[Panels] ShowHidden`, `[Tools] Editor`, `[ButtonBar] Show`.

- [ ] **Step 1: Build the smoke binary**

Run: `cargo build --release --target-dir target\m4`
Expected: `Finished`, `target\m4\release\RustCommander.exe` is new.

- [ ] **Step 2: Write `scripts/smoke_config.ps1`**, modelled on
  `scripts/smoke_buttonbar.ps1` (INI backup and restore, files only in
  `%TEMP%\sc-smoke-config`, the `Check` helper, `-Shots`). It starts with a dark theme, the
  button bar shown, hidden files not shown, and a folder with one hidden file in the left
  panel, and `Editor=code.exe`. The pages are the frame's `#32770` children; the one shown
  is the visible one. A row or a combo entry chosen with a message does not tell the parent:
  the script sends `WM_COMMAND` with `LBN_SELCHANGE` or `CBN_SELCHANGE` after it. Checks:
  1. `Cmd::Options` opens a window titled `Configuration`; the list has 6 rows; the title
     strip says `Layout`; Apply is disabled.
  2. Row 3 (Operation) chosen: the title strip says `Edit/View` and the visible page has
     control 740. Row 4: the same page.
  3. Layout, a click on box 710: Apply is enabled. Apply clicked: the window is still open,
     Apply is disabled.
  4. Display, box 720, Apply: the left list has one row more.
  5. Color, combo 730 to row 1 (`Light`), Apply: the window still answers (its title can
     be read) and Apply is disabled.
  6. Edit/View, edit 740 set to spaces: Apply is enabled (the editor was `code.exe`). Apply:
     the edit shows `notepad.exe`, Apply is disabled. Then the edit set to `write.exe`, OK: the window is gone.
  7. `Cmd::Options` again: the title strip says `Edit/View` (the section it was closed on).
     Updates, a click on box 750, Cancel. Opened again: box 750 is as it was before the click.
  8. The app closed the normal way; the INI then has `Mode=light`, `ShowHidden=1`,
     `Editor=write.exe`, `[ButtonBar] Show=0`, and `CheckAtStartup` as at the start.

- [ ] **Step 3: Run it and the smokes that share the settings**

Run: `powershell -File scripts\smoke_config.ps1`
Expected: every line starts with `ok`, none with `FAIL`.

Run: `powershell -File scripts\smoke_all.ps1 smoke_m5,smoke_buttonbar,smoke_menu`
Expected: no `FAIL`.

- [ ] **Step 4: Update the README.** The shortcut table row `Ctrl+,` reads `Configuration`;
  the sentence about extensions says "an option on the Display page of the configuration
  window (Ctrl+,)"; the Updates paragraph's "*Configuration > Options*" stays.

- [ ] **Step 5: Commit**

```bash
git add scripts/smoke_config.ps1 scripts/smoke_all.ps1 README.md
git commit -m "test(smoke): the configuration window; docs: README"
```
