# Fonts and colors in the configuration window — design

## Intent

The file list is in one font and each theme in one set of colors, both fixed in the code. The
user wants to fit the look to their eyes and habits, as in Total Commander, without building
the app. The configuration window (2026-12-21) was made to take such pages; this step adds
the first two: **Font** and the color part of **Color**.

The user approved the mockup of both pages and what is on them (2026-12-21).

## Goals

- Display gets a second sub-section, **Font**, before Color:

  ```
  Display
    Font        File list font:
                [ Segoe UI, 9 pt - report.pdf              ] [Change...] [Default]
                Viewer, compare and console font:
                [ Consolas, 10 pt - fn main() {}           ] [Change...] [Default]
                note: Menus, bars, tabs and dialogs keep the Windows font.
    Color       Theme: [Same as Windows v]
                [x] Dark menus and scroll bars (undocumented API)
                Colors of the [Dark v] theme:                    [Default colors]
                [##] Background           [##] Mark on hidden files
                [##] Text                 [##] Compare: only here
                [##] Cursor and highlight [##] Compare: newer
                [##] Highlighted text     [##] Compare: differs
                [##] Marked files
                note: The dark menus option takes effect after a restart.
  ```

- **File list font**: the font of the rows and the column titles of both panels and of the
  in-place rename box. Default: the Windows message font, as today.
- **Viewer, compare and console font**: the one monospace font of the F3 viewer, the file
  compare window and the consoles in tabs. Default: Consolas 10 pt, which is today's 13
  pixels at 96 DPI. Its chooser lists fixed-pitch fonts only.
- Each font line shows the font's name and size, written in that font. **Change...** opens
  Windows' font dialog; **Default** goes back to the default.
- **Colors**: nine of a theme's colors, each a swatch that opens Windows' color dialog:

  | On the page | Palette field |
  |---|---|
  | Background | `list_bg` |
  | Text | `list_text` |
  | Cursor and highlight | `active_bg` |
  | Highlighted text | `active_text` |
  | Marked files | `marked` |
  | Mark on hidden files | `hidden_mark` |
  | Compare: only here | `cmp_only` |
  | Compare: newer | `cmp_newer` |
  | Compare: differs | `cmp_differs` |

- The colors of the light and of the dark theme are apart. The small list chooses whose are
  shown; it starts on the theme the app is in. **Default colors** takes the shown theme's
  colors back to the built-in ones (all of them, those set in the file too).
- OK and Apply apply at once, as for the other pages: the panels and the consoles are in
  the new font and colors without a restart. A viewer or compare window that is open keeps
  its font until it is opened next; its colors follow as they do on a change of theme today.
- Changing something on these pages enables Apply like any other change; Cancel drops what
  was not applied.
- `RustCommander.ini` holds only what differs from the defaults:

  ```ini
  [Fonts]
  List=Segoe UI,11
  Mono=Cascadia Mono,10,bold

  [Colors.Dark]
  ListBg=#101418
  Marked=#FFD75F
  ```

  A font is `name,size in points` with `,bold` and `,italic` when set. A color is
  `#RRGGBB`. Every field of the palette can be set in the file by its name in this
  spelling (`WindowBg`, `TextDim`, `DiffAdded`, `ScrollThumb`, ...), the nine of the page
  and the others alike. A section or key that is not there means the default.
- The font and the color dialog open in the middle of the configuration window, as every
  dialog of the app does.

## Non-goals

- A preview panel with sample files on the Color page, and colors by file type, as Total
  Commander has. Apply shows the result in the panels behind the window.
- Fonts for the menus, the bars, the tabs and the dialogs.
- The 16 colors of the console.
- A dark font or color dialog: they are Windows' own and stay light in the dark theme.
- Hotkeys (the next step).

## Anti-goals

- A settings file written before this change that reads otherwise after it, or a file
  without the new sections that looks otherwise than today.
- A font or a line of the file that cannot be used (a font that is not installed, a size of
  0 or 500, `#12`, a name that is no palette field) breaking the look or the start: it is
  left out, the default stands, and the rest of the file counts.
- Page-specific code in the frame of the configuration window. The frame learns one new
  thing, that a page may handle its own messages; what a page does with them is the page's.
- A theme change that loses the user's colors, or colors of one theme showing in the other.

## Constraints

- The pages are `Page` entries of `config_dialog/pages.rs`; the frame knows nothing of what
  is on a page. `Page` has no way yet for a page to act on a click of one of its buttons or
  to paint a control of its own; the review of the window named this as the one extension
  these pages need.
- What the window edits is `config_dialog::Values`; applying is `MainWindow::apply_settings`
  with `Changes::between` saying what to redo.
- `Theme::new(is_dark, dpi)` builds a theme from the constant `LIGHT` / `DARK` palettes and
  the Windows message font; tests build themes this way. The main window makes its themes
  in four places (start, DPI change, settings change, `refresh_theme`).
- `active_bg` / `active_text` are the app's highlight everywhere, not only the cursor row:
  the path bar of the active panel, the selection in the viewer and the consoles, the
  chosen row of dialog lists, menus. The page names them "Cursor and highlight" for that.
- The list control takes its row height from its font; the monospace windows measure their
  cell from theirs (`make_font` in `viewer.rs` and `filecompare.rs`, `make_fonts` in
  `terminal.rs`), each with its own bold and italic variants where it has them.
- Settings are read and written by `sc-core/src/settings.rs` through `ini.rs`, which is
  tested without a window; `sc-core` has no window types (the palette is `sc-app`'s).
- No new crate: the font and color dialogs are `ChooseFontW` and `ChooseColorW`.

## Approaches

1. **Overrides laid over the built-in palettes and fonts** (picked). The settings hold what
   the user changed: per theme a list of `name = color`, and two optional fonts.
   `Theme` is built from the built-in palette of its mode with the overrides of that mode
   laid over it, and carries the list font and the description of the monospace font. The
   default look stays in the code, the file stays small, and a new built-in color reaches
   every user.
2. **The whole palette in the settings.** Every color of both themes written to the file.
   Dropped: 46 lines nobody asked for, and a later change of a default would not reach a
   file that froze the old value.
3. **Named color schemes** (pick one of several, edit a copy). Dropped: more than was asked;
   the two themes are the schemes there are.

## Decided

- The two pages and what is on them (the user approved the mockup): two fonts, nine colors
  per theme, the theme chooser for the colors, Default buttons.
- Windows' own font and color dialogs (the user chose the window with standard pickers
  over own dark ones on 2026-12-21, knowing they stay light).
- My calls, open to correction: the INI format above; font sizes in points; the monospace
  default named as 10 pt; "Cursor and highlight" as the name of `active_bg`; a viewer or
  compare window that is open keeps its font; Default colors also clears colors that were
  set in the file only; approach 1.

## Left to the builder

- Where the types live. Suggested: the font and color overrides as plain data in `sc-core`
  (`settings.rs`, parsed and written there, with tests), the mapping of color names to
  palette fields in `sc-app/src/theme.rs`.
- The shape of the page hook on `Page` (one function for the page's messages, or one for
  commands and one for drawing) and how a page keeps what is not in its controls (the
  chosen fonts and colors).
- How the monospace windows get the font description, and how the consoles take a new one
  while they run.
- The exact layout of the two pages within the page area, and whether the swatches are
  owner-drawn buttons or statics.
- What the font line shows for a bold or italic font.
- Tests: parsing and writing of the two INI parts and of every refusal in the anti-goals;
  the palette with overrides; `Changes` for fonts and colors; the name on a font line.
  Smoke: the new pages in `smoke_config.ps1` as far as they can be driven without the
  Windows dialogs (Default buttons, the theme chooser, values from the INI shown on the
  page), and the panels taking a font and colors set in the INI.
- README: the features list and the roadmap ("Configurable fonts, colors" is done; hotkeys
  stay planned). `docs/PLAN.md` is on another branch and is not touched here.
