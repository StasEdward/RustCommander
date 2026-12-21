# Fonts and Colors Pages Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The configuration window gets a Font page (file list font, monospace font) and a
color part on its Color page (nine colors per theme); both are kept in `RustCommander.ini`
and applied without a restart.

**Architecture:** The settings hold only what the user changed: two optional `FontSpec`s
and, per theme, a list of `name = color` (`sc-core`, tested without a window). A `Theme` is
built from the built-in palette of its mode with that mode's colors laid over it, and
carries the list font and the description of the monospace font; the three monospace
windows make their fonts through one function. The frame of the configuration window learns
one thing: a page may handle its own messages and keep values that are not in its controls
in a draft the frame holds. The two pages are `Page` entries.

**Tech Stack:** Rust 2024, `windows` 0.101 (`ChooseFontW`, `ChooseColorW`, GDI). No new
dependency.

**Spec:** `docs/superpowers/specs/2026-12-21-config-fonts-colors-design.md`

## Global Constraints

- A settings file without `[Fonts]`, `[Colors.Light]`, `[Colors.Dark]` gives exactly
  today's look: the Windows message font in the lists, Consolas at `-scale(13, dpi)` pixels
  in the viewer, the compare window and the consoles, the `LIGHT` / `DARK` palettes.
- The INI holds only what differs from the defaults; a section with nothing in it is not
  written. Fonts: `name,size` in points, then `,bold` and `,italic` when set. Colors:
  `#RRGGBB`. Color names are the palette's field names in PascalCase (`ListBg`).
- A font or a color line that cannot be used is left out and the default stands: a name
  that is empty or longer than 31 characters, a size outside 6..=72, a color that is not
  `#` and six hex digits, a name that is no palette field. Nothing of it stops the start.
- Texts exactly as in the spec's page sketch. The nine colors and their palette fields as
  in the spec's table.
- The frame (`config_dialog/frame.rs`) gets no code that names a font or a color.
- Every window and hook procedure runs under `crate::crash::guard`; every `unsafe` block
  has a true `SAFETY` comment; `powershell -File scripts\check.ps1` and
  `cargo fmt --all -- --check` pass after every task.
- No reference to the frame's state is alive across a call that can send the dialog
  messages, open another dialog or run the apply callback.
- UI text, comments and docs in English, in the existing comment style.

## Review Focus

- A font named in the INI that is not installed, or was removed since: Windows gives a
  substitute; the app starts, the lists are readable, the Font page names what the file
  says (Task 1 test `a_font_line_that_cannot_be_used_is_no_font`, Task 5 smoke check with
  `List=No Such Font Xyz,11`).
- The default look at 125 % scaling: the monospace font is `-scale(13, 120)` = 16 pixels as
  today, not the 17 that 10 pt would round to (Task 2 test
  `the_default_monospace_height_is_todays`).
- A change of theme with colors set for one theme only: the other theme shows none of
  them, and changing back shows them again (Task 2 test
  `colors_of_one_theme_stay_out_of_the_other`).
- Cancel in the font or color dialog: nothing changes and Apply stays disabled; Default
  pressed when nothing was set: no change either (Task 3 and 4 steps, Task 5 smoke check
  for Default).
- A much larger list font: the rows grow, the columns are fitted anew, the in-place rename
  box is in the new font, and nothing of a row is cut (Task 2 step 5, Task 5 smoke check
  on rows per page, manual look).
- A console with a running program when the monospace font changes: the grid is fitted to
  the new cell and the program is told its new size, as on a resize (Task 2 step 6, manual
  check).

---

### Task 1: Fonts and colors in the settings file

**Files:**
- Modify: `crates/sc-core/src/settings.rs`

**Interfaces:**
- Produces:
  ```rust
  /// A font the user chose.
  #[derive(Clone, Debug, PartialEq, Eq)]
  pub struct FontSpec { pub name: String, pub size: u32 /* points */, pub bold: bool, pub italic: bool }
  impl FontSpec {
      /// `Segoe UI,11` / `Cascadia Mono,10,bold,italic`; None for anything else.
      pub fn parse(text: &str) -> Option<FontSpec>;
      pub fn to_ini(&self) -> String;
  }
  #[derive(Clone, Debug, Default, PartialEq, Eq)]
  pub struct Fonts { pub list: Option<FontSpec>, pub mono: Option<FontSpec> }
  /// The palette's colors by their names in the file, in the palette's order.
  pub const COLOR_NAMES: [&str; 23];
  /// Colors set for one theme: names of `COLOR_NAMES`, in that order, with 0xRRGGBB.
  pub type ColorSet = Vec<(&'static str, u32)>;
  #[derive(Clone, Debug, Default, PartialEq, Eq)]
  pub struct Colors { pub light: ColorSet, pub dark: ColorSet }
  impl Colors { pub fn of(&self, dark: bool) -> &ColorSet; pub fn of_mut(&mut self, dark: bool) -> &mut ColorSet; }
  pub fn parse_color(text: &str) -> Option<u32>;   // "#101418" -> 0x101418
  pub fn color_text(rgb: u32) -> String;           // 0x101418 -> "#101418"
  /// Sets `name` in `set` (kept in `COLOR_NAMES` order); a name that is not one is ignored.
  pub fn set_color(set: &mut ColorSet, name: &str, rgb: u32);
  ```
  `Settings` gains `pub fonts: Fonts` and `pub colors: Colors`, read in `from_ini` and
  written in `write_to`.
- `COLOR_NAMES`, in order: `WindowBg PanelBg Splitter StatusBg Text TextDim ListBg ListText
  Marked HiddenMark ActiveBg ActiveText CmpOnly CmpNewer CmpDiffers DiffRemoved DiffAdded
  DiffChanged DiffGap ScrollTrack ScrollThumb ScrollThumbHot ScrollThumbPressed`.
- INI: section `Fonts`, keys `List`, `Mono`; sections `Colors.Light`, `Colors.Dark`, keys
  the color names.

- [ ] **Step 1: Write the failing tests** in `settings.rs` tests

```rust
#[test]
fn a_font_is_read_and_written_back() {
    let f = FontSpec::parse("Cascadia Mono, 10 , Bold,italic").unwrap();
    assert_eq!(f, FontSpec { name: "Cascadia Mono".into(), size: 10, bold: true, italic: true });
    assert_eq!(f.to_ini(), "Cascadia Mono,10,bold,italic");
    assert_eq!(FontSpec::parse("Segoe UI,11").unwrap().to_ini(), "Segoe UI,11");
}

#[test]
fn a_font_line_that_cannot_be_used_is_no_font() {
    for bad in ["", "Segoe UI", ",11", "Segoe UI,0", "Segoe UI,5", "Segoe UI,73", "Segoe UI,x",
                "Segoe UI,11,heavy", "A name of thirty-two characters!,11"] {
        assert_eq!(FontSpec::parse(bad), None, "{bad:?}");
    }
    assert!(FontSpec::parse("A name of thirty-one characters,6").is_some());
    assert!(FontSpec::parse("X,72").is_some());
}

#[test]
fn colors_are_six_hex_digits_after_a_hash() {
    assert_eq!(parse_color("#101418"), Some(0x101418));
    assert_eq!(parse_color(" #FFd75f "), Some(0xFFD75F));
    for bad in ["", "#12", "101418", "#10141G", "#1014188", "red"] {
        assert_eq!(parse_color(bad), None, "{bad:?}");
    }
    assert_eq!(color_text(0x101418), "#101418");
    assert_eq!(color_text(0x00000A), "#00000A");
}

#[test]
fn fonts_and_colors_come_from_the_file_and_go_back() {
    let ini = Ini::parse("[Fonts]\nList=Segoe UI,11\nMono=nonsense\n[Colors.Dark]\nMarked=#FFD75F\nListBg=#101418\nNoSuchColor=#000000\nText=#12\n");
    let s = Settings::from_ini(&ini);
    assert_eq!(s.fonts.list, FontSpec::parse("Segoe UI,11"));
    assert_eq!(s.fonts.mono, None, "a line that cannot be used: the default");
    // In the palette's order, whatever the file's.
    assert_eq!(s.colors.dark, vec![("ListBg", 0x101418), ("Marked", 0xFFD75F)]);
    assert!(s.colors.light.is_empty());
    let mut out = Ini::new();
    s.write_to(&mut out);
    assert_eq!(out.get("Fonts", "List"), Some("Segoe UI,11"));
    assert_eq!(out.get("Fonts", "Mono"), None);
    assert_eq!(out.get("Colors.Dark", "ListBg"), Some("#101418"));
    assert_eq!(Settings::from_ini(&out).colors, s.colors);
}

#[test]
fn defaults_write_none_of_the_new_sections() {
    let mut ini = Ini::parse("[Fonts]\nList=Segoe UI,11\n[Colors.Light]\nMarked=#FF0000\n");
    Settings::default().write_to(&mut ini); // the user pressed Default
    let text = ini.to_string();
    for gone in ["[Fonts]", "[Colors.Light]", "[Colors.Dark]", "Marked", "List="] {
        assert!(!text.contains(gone), "{gone} in:\n{text}");
    }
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
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p sc-core settings`
Expected: does not compile (`FontSpec`, `parse_color`, ... not found).

- [ ] **Step 3: Implement** the types, the functions and the reading and writing. Writing
  clears the three sections first and sets what there is; a section left without keys must
  not appear in the text (if `Ini::clear_section` leaves an empty header, make it remove the
  section).

- [ ] **Step 4: Run all checks**

Run: `powershell -File scripts\check.ps1`
Expected: `clippy exit: 0`, `test exit: 0`.

- [ ] **Step 5: Commit**

```bash
git add crates/sc-core/src
git commit -m "feat(settings): fonts and theme colors in the settings file"
```

---

### Task 2: A theme built with the user's fonts and colors

**Files:**
- Modify: `crates/sc-app/src/theme.rs`, `crates/sc-app/src/window.rs` (the four
  `Theme::new` calls), `crates/sc-app/src/listview.rs`, `crates/sc-app/src/viewer.rs`,
  `crates/sc-app/src/filecompare.rs`, `crates/sc-app/src/terminal.rs`,
  `crates/sc-app/src/config_dialog.rs` (`Values`, `Changes`),
  `crates/sc-app/src/window/config.rs`

**Interfaces:**
- Consumes: `FontSpec`, `Fonts`, `Colors`, `ColorSet`, `COLOR_NAMES` (Task 1).
- Produces, in `theme.rs`:
  ```rust
  /// `base` with the colors of `set` laid over it.
  pub fn palette_with(base: Palette, set: &ColorSet) -> Palette;
  /// The color of the palette field named `name` (a name of `COLOR_NAMES`).
  pub fn color_of(palette: &Palette, name: &str) -> Option<COLORREF>;
  pub fn colorref(rgb: u32) -> COLORREF;   // 0xRRGGBB -> COLORREF
  pub fn rgb_of(color: COLORREF) -> u32;
  /// The height for CreateFont of the monospace font: today's 13 pixels at 96 DPI when
  /// none is chosen, else the chosen size in points.
  pub fn mono_height(spec: Option<&FontSpec>, dpi: u32) -> i32;
  /// The monospace font of the viewer, the compare window and the consoles.
  pub fn mono_font(spec: Option<&FontSpec>, dpi: u32, bold: bool, italic: bool) -> HFONT;
  /// The file list font as the Font page names it when none is chosen.
  pub fn default_list_font(dpi: u32) -> FontSpec;
  pub const DEFAULT_MONO: (&str, u32) = ("Consolas", 10);
  impl Theme {
      /// `new` is `styled` with no fonts and no colors chosen.
      pub fn styled(is_dark: bool, dpi: u32, fonts: &Fonts, colors: &Colors) -> Theme;
  }
  ```
  `Theme` gains `pub list_font: HFONT` (the chosen font, or the same handle as `font`; a
  chosen one is deleted in `Drop`) and `pub mono: Option<FontSpec>`. `Palette` also derives
  `PartialEq`.
- Produces, in `config_dialog.rs`: `Values` gains `pub fonts: Fonts` and
  `pub colors: Colors`; `Changes` gains `pub look: bool` (fonts or colors changed).
- Produces, in `window.rs`: `fn make_theme(&self, is_dark: bool, dpi: u32) -> Theme`
  (`Theme::styled` with the settings' fonts and colors), used at all four places.

- [ ] **Step 1: Write the failing tests** in `theme.rs` tests and `config_dialog.rs` tests

```rust
// theme.rs
#[test]
fn every_color_name_is_a_field_of_its_own() {
    for (i, name) in COLOR_NAMES.iter().enumerate() {
        let set: ColorSet = vec![(*name, 0x010203 + i as u32)];
        let p = palette_with(DARK, &set);
        assert_eq!(color_of(&p, name), Some(colorref(0x010203 + i as u32)), "{name}");
        // One field changed, the others as they were.
        let same = COLOR_NAMES.iter().filter(|n| color_of(&p, n) == color_of(&DARK, n)).count();
        assert_eq!(same, COLOR_NAMES.len() - 1, "{name}");
    }
    assert_eq!(color_of(&DARK, "Nope"), None);
    assert_eq!(palette_with(LIGHT, &ColorSet::new()), LIGHT);
}

#[test]
fn a_color_of_the_file_is_red_green_blue() {
    assert_eq!(colorref(0x102030), rgb(0x10, 0x20, 0x30));
    assert_eq!(rgb_of(rgb(0x10, 0x20, 0x30)), 0x102030);
}

#[test]
fn colors_of_one_theme_stay_out_of_the_other() {
    let colors = Colors { dark: vec![("ListBg", 0x101418)], light: vec![] };
    let none = Fonts::default();
    assert_eq!(Theme::styled(true, 96, &none, &colors).palette.list_bg, colorref(0x101418));
    assert_eq!(Theme::styled(false, 96, &none, &colors).palette, LIGHT);
    assert_eq!(Theme::new(true, 96).palette, DARK);
}

#[test]
fn the_default_monospace_height_is_todays() {
    for dpi in [96, 120, 144, 168, 192] {
        assert_eq!(mono_height(None, dpi), -crate::util::scale(13, dpi), "{dpi}");
    }
    let ten = FontSpec::parse("Consolas,10").unwrap();
    assert_eq!(mono_height(Some(&ten), 96), -13);
    assert_eq!(mono_height(Some(&FontSpec::parse("Consolas,12").unwrap()), 144), -24);
}

// config_dialog.rs, in changes_name_what_to_redo
assert_eq!(with(|v| v.fonts.list = FontSpec::parse("Arial,12")), only(Changes { look: true, ..none }));
assert_eq!(with(|v| v.colors.dark = vec![("Marked", 1)]), only(Changes { look: true, ..none }));
```
(`base()` of the `config_dialog` tests gets `fonts: Fonts::default(), colors: Colors::default()`.)

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p sc-app theme` and `cargo test -p sc-app config_dialog`
Expected: do not compile.

- [ ] **Step 3: Implement the theme side**: the functions above; `Theme::styled` lays
  `colors.of(is_dark)` over the built-in palette (the brushes are made from the result) and
  makes the list font from `fonts.list` (height `-(size * dpi + 36) / 72`, weight and
  italic from the spec; a font Windows cannot make: the message font).

- [ ] **Step 4: Run the tests to see them pass**

Run: `cargo test -p sc-app theme` and `cargo test -p sc-app config_dialog`
Expected: pass.

- [ ] **Step 5: The lists.** `listview::apply_theme` sends `theme.list_font`; the in-place
  rename box takes the list's font. `MainWindow::apply_settings` writes `fonts` and `colors`
  into the settings and, for `changes.look`, rebuilds the theme (`refresh_theme(true)`),
  fits the columns of both lists (`listview::fit_columns`) and redraws them, as the
  `theme` and `ext_after_name` branches do. `settings_values` reads the two fields.

- [ ] **Step 6: The monospace windows.** `viewer::make_font`, `filecompare::make_font` and
  `terminal::make_fonts` make their fonts with `theme::mono_font` (their three
  `CreateFontW` calls have the same parameters today); each keeps the `Option<FontSpec>`
  of the theme it was last given. `Terminal::apply_theme` makes the fonts anew and fits the
  grid when the DPI **or the font description** changed, as it does for the DPI today.

- [ ] **Step 7: Run all checks**

Run: `powershell -File scripts\check.ps1`
Expected: `clippy exit: 0`, `test exit: 0`.

- [ ] **Step 8: Commit**

```bash
git add crates/sc-app/src
git commit -m "feat(theme): a theme takes the user's fonts and colors"
```

---

### Task 3: A page's own messages, and the Font page

**Files:**
- Modify: `crates/sc-app/src/config_dialog.rs` (`Section::Font`),
  `crates/sc-app/src/config_dialog/frame.rs`, `crates/sc-app/src/config_dialog/pages.rs`
- Create: `crates/sc-app/src/config_dialog/font_page.rs`
- Modify: `scripts/smoke_config.ps1` (one row more in the list)

**Interfaces:**
- Consumes: `Values.fonts`, `theme::{default_list_font, DEFAULT_MONO}`,
  `util::center_on_owner`.
- Produces, in `config_dialog.rs`: `Section::Font` between `Display` and `Color`, title
  `Font`, indent 1, its own page. `SECTIONS` has 7 entries, `PAGES` 6.
- Produces, in `pages.rs`: `Page` gains
  ```rust
  /// The page's own handling of a message, before the frame's for all pages. `Some(r)`:
  /// handled, `r` is the answer. After a WM_COMMAND the frame is told that a value may
  /// have changed, whatever this returns.
  pub message: Option<fn(page: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<isize>>,
  ```
- Produces, in `frame.rs`:
  ```rust
  /// Values that are on no control: a page reads and changes them in its `load`, `store`
  /// and `message`. The frame sets the draft to the values it loads the pages with.
  /// `f` makes no calls that send messages.
  pub(super) fn draft<R>(page: HWND, f: impl FnOnce(&mut Values) -> R) -> R;
  /// Whether the window is shown in the dark theme now.
  pub(super) fn dark_now(page: HWND) -> bool;
  ```
- Produces, in `font_page.rs`:
  ```rust
  /// `Segoe UI, 11 pt, bold - report.pdf`
  pub(super) fn font_line(font: &FontSpec, sample: &str) -> String;
  /// What the user chose in Windows' font dialog, or None for Cancel.
  fn choose_font(owner: HWND, start: &FontSpec, fixed_pitch: bool) -> Option<FontSpec>;
  ```
- Control ids of the Font page: list sample 760, its Change 761, its Default 762; mono
  sample 763, Change 764, Default 765; the two headings 766 and 767; the note 768. Samples:
  `report.pdf` and `fn main() {}`.

- [ ] **Step 1: Write the failing tests** (`config_dialog.rs`, `font_page.rs`)

```rust
// config_dialog.rs: sections_in_list_order now expects
["Layout", "Display", "Font", "Color", "Operation", "Edit/View", "Updates"]   // titles
[0, 0, 1, 1, 0, 1, 0]                                                            // indents
// a_heading_shows_its_first_page: PAGES.len() == 6
// every_value_is_on_a_page: for id in [761, 762, 764, 765] ids(Section::Font) contains it

// font_page.rs
#[test]
fn a_font_line_names_the_font_and_shows_a_sample() {
    let f = |s| FontSpec::parse(s).unwrap();
    assert_eq!(font_line(&f("Segoe UI,9"), "report.pdf"), "Segoe UI, 9 pt - report.pdf");
    assert_eq!(font_line(&f("Cascadia Mono,10,bold,italic"), "fn main() {}"),
               "Cascadia Mono, 10 pt, bold, italic - fn main() {}");
}
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p sc-app config_dialog`
Expected: do not compile / fail on the section list.

- [ ] **Step 3: The frame.** `State` gets `draft: Values`, set to the values the pages are
  loaded with at init and after every apply, before the `load` calls. `page_proc` calls the
  page's `message` first for every message once the state is there; the other five pages
  have `message: None`.

- [ ] **Step 4: The Font page.** `load` shows each font's line in its sample (the chosen
  font, or `default_list_font` / `DEFAULT_MONO`), drawn in that font at the window's DPI;
  the page owns the two sample fonts and deletes them when it is destroyed. `store` copies
  `draft.fonts`. `message`: Change opens `ChooseFontW` (`CF_SCREENFONTS |
  CF_INITTOLOGFONTSTRUCT | CF_ENABLEHOOK`, plus `CF_FIXEDPITCHONLY` for the monospace
  font; the hook centres the dialog on the configuration window); OK sets the draft's font
  and the sample, Cancel changes nothing. Default sets the draft's font to None. The size
  is the dialog's `iPointSize / 10`; bold is a weight of 600 or more.

- [ ] **Step 5: Run the tests, then fix the row numbers of the smoke test**

Run: `cargo test -p sc-app config_dialog`
Expected: pass.

In `scripts/smoke_config.ps1` the list has 7 rows and one more Down is needed before
Color, Operation, Edit/View and Updates; the row numbers in its checks grow by one.

Run: `cargo build --release --target-dir target\m4`, then
`powershell -File scripts\smoke_config.ps1`
Expected: `all ok`.

- [ ] **Step 6: Run all checks and commit**

Run: `powershell -File scripts\check.ps1`
Expected: `clippy exit: 0`, `test exit: 0`.

```bash
git add crates/sc-app/src scripts/smoke_config.ps1
git commit -m "feat(config): Font page; a page may handle its own messages"
```

---

### Task 4: The colors on the Color page

**Files:**
- Create: `crates/sc-app/src/config_dialog/color_page.rs` (the Color page moves here from
  `pages.rs`)
- Modify: `crates/sc-app/src/config_dialog/pages.rs`

**Interfaces:**
- Consumes: `frame::{draft, dark_now}`, `Page.message` (Task 3); `theme::{palette_with,
  color_of, rgb_of, colorref, LIGHT, DARK}`; `settings::set_color`.
- Produces, in `color_page.rs`:
  ```rust
  /// The colors of the page: swatch id, its label's id, the label, the palette name.
  pub(super) const SWATCHES: [(i32, i32, &str, &str); 9];
  /// What a swatch shows: the color set for that theme, else the built-in one.
  pub(super) fn shown(colors: &Colors, dark: bool, name: &str) -> COLORREF;
  /// What the user chose in Windows' color dialog, or None for Cancel.
  fn choose_color(owner: HWND, start: COLORREF) -> Option<COLORREF>;
  ```
- Control ids added to the Color page: the theme chooser of the colors 732 (entries `Dark`,
  `Light`), `Default colors` 733, the texts `Colors of the` 738 and `theme:` 739; swatches
  770 to 778 with labels 780 to 788, in the order of the spec's table. Two columns, five
  rows and four, between the check box and the note.

- [ ] **Step 1: Write the failing tests** in `color_page.rs`

```rust
#[test]
fn the_nine_colors_of_the_page_are_palette_fields() {
    let names: Vec<_> = SWATCHES.iter().map(|s| s.3).collect();
    assert_eq!(names, ["ListBg", "ListText", "ActiveBg", "ActiveText", "Marked",
                       "HiddenMark", "CmpOnly", "CmpNewer", "CmpDiffers"]);
    let labels: Vec<_> = SWATCHES.iter().map(|s| s.2).collect();
    assert_eq!(labels, ["Background", "Text", "Cursor and highlight", "Highlighted text",
                        "Marked files", "Mark on hidden files", "Compare: only here",
                        "Compare: newer", "Compare: differs"]);
    for s in SWATCHES {
        assert!(color_of(&DARK, s.3).is_some(), "{}", s.3);
    }
}

#[test]
fn a_swatch_shows_the_set_color_or_the_built_in_one() {
    let colors = Colors { dark: vec![("Marked", 0x112233)], light: vec![] };
    assert_eq!(shown(&colors, true, "Marked"), colorref(0x112233));
    assert_eq!(shown(&colors, false, "Marked"), LIGHT.marked);
    assert_eq!(shown(&colors, true, "ListBg"), DARK.list_bg);
}
```
and in `config_dialog.rs`, `every_value_is_on_a_page`: `ids(Section::Color)` contains 732,
733 and every id of 770..=778.

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p sc-app config_dialog`
Expected: do not compile.

- [ ] **Step 3: Implement.** The swatches are owner-drawn buttons painted with `shown` for
  the theme the chooser names; the chooser starts on `dark_now`. A click opens
  `ChooseColorW` (`CC_RGBINIT | CC_FULLOPEN | CC_ENABLEHOOK`, the hook centres it; its 16
  custom colors are kept while the app runs); OK sets the color in the draft for the shown
  theme with `set_color` and repaints the swatch, Cancel changes nothing. `Default colors`
  empties the shown theme's set. A change of the chooser repaints the swatches and is no
  change of a value. `store` copies `draft.colors`; the theme mode and the check box stay
  as they are.

- [ ] **Step 4: Run all checks and commit**

Run: `powershell -File scripts\check.ps1`
Expected: `clippy exit: 0`, `test exit: 0`.

```bash
git add crates/sc-app/src
git commit -m "feat(config): colors of the panel on the Color page, for each theme"
```

---

### Task 5: Smoke test and README

**Files:**
- Create: `scripts/smoke_look.ps1`
- Modify: `scripts/smoke_all.ps1`, `README.md`

**Interfaces:**
- Consumes: the control ids of Tasks 3 and 4; list view messages `LVM_GETBKCOLOR`
  (0x1000) and `LVM_GETCOUNTPERPAGE` (0x1028), which answer with a number.

- [ ] **Step 1: Build the smoke binary**

Run: `cargo build --release --target-dir target\m4`
Expected: `Finished`.

- [ ] **Step 2: Write `scripts/smoke_look.ps1`**, modelled on `scripts/smoke_config.ps1`.
  Three starts of the app, each with its own INI:
  1. No new sections, dark theme: the left list's background is `0x191919`; its rows per
     page are remembered as the default. The Font page's samples say
     `... - report.pdf` and `Consolas, 10 pt - fn main() {}`; Default on either leaves
     Apply disabled.
  2. `[Fonts] List=Segoe UI,20` and `[Colors.Dark] ListBg=#102030`, `Marked=#12`: the
     background is `0x302010` (a COLORREF is blue, green, red); fewer rows per page than
     the default; the list sample says `Segoe UI, 20 pt - report.pdf`. On the Font page
     Default for the list font, on the Color page `Default colors`, then Apply: the
     background is `0x191919` and the rows per page are the default again, while the
     window is still open. After the app ended, the INI has no `[Fonts]` and no
     `[Colors.Dark]`.
  3. `[Fonts] List=No Such Font Xyz,11`, `Mono=Consolas,500`: the app starts and still
     runs; the list sample names `No Such Font Xyz, 11 pt`; the mono sample is the default.

- [ ] **Step 3: Run it and the neighbours**

Run: `powershell -File scripts\smoke_look.ps1`
Expected: every line starts with `ok`; `all ok`.

Run: `scripts\smoke_config.ps1`, `scripts\smoke_center.ps1`, `scripts\smoke_m5.ps1`
Expected: no `FAIL`.

- [ ] **Step 4: Look at it** with `-Shots`: the Font page, the Color page in the dark and in
  the light theme, the main window with the 20 pt list font. By hand, not in the smoke
  test: the font and the color dialog open in the middle of the window, OK takes the
  choice, Cancel does not.

- [ ] **Step 5: README and commit.** Add `smoke_look` to `smoke_all.ps1`. In the README a
  feature paragraph on the two pages and the INI format, and in the roadmap "Configurable
  fonts, colors" moves to Done (hotkeys stay planned).

```bash
git add scripts README.md
git commit -m "test(smoke): fonts and colors; docs: README"
```
