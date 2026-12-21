# Configuration window with sections — design

## Intent

The settings dialog is one page with nine options, and three bigger groups are waiting for
a place: fonts, colors and hotkeys. Before those are built, the dialog becomes a
configuration window like Total Commander's: a list of sections on the left, the page of
the chosen section on the right. This step builds the window and moves the options that
exist today into it. It adds no new option.

The user asked for it with a screenshot of Total Commander's Configuration window and chose
"the window and today's options" over adding new Layout switches in the same step.

## Goals

- **Configuration > Options...** and **Ctrl+,** open a modal window titled *Configuration*.
- Left: the list of sections, sub-sections indented. Right: a title strip with the section
  name and, under it, the page. Bottom right: **OK**, **Cancel**, **Apply**.
- Sections and what is on them, with the texts of today's dialog:

  ```
  Layout        Show button bar
  Display       Show hidden files
                Show system files
                Show icons for special folders: normal file system
                Show file extensions directly after the file name
    Color       Theme: Same as Windows / Light / Dark
                Dark menus and scroll bars (undocumented API)
                note: The dark menus option takes effect after a restart.
  Operation     (no page of its own: choosing it shows Edit/View)
    Edit/View   F4 editor: [..............]
                note: The editor gets the file path in quotes.
  Updates       Check for updates at startup
  ```

- **OK** applies what changed and closes. **Apply** applies and leaves the window open.
  **Cancel** and Esc close without applying what was changed since the last Apply; what
  Apply already applied stays.
- Apply is disabled while nothing differs from what is applied, as in Windows' own dialogs.
- Applying does exactly what the dialog does today for each option (theme repaint, panels
  re-read, columns fitted, settings saved soon), and for *Show button bar* what
  **Show > Button Bar** does.
- After an Apply that changes the theme, the configuration window itself is in the new
  theme.
- **Show > Hidden Files**, **System Files** and **Button Bar** stay in the menu and show
  the same state as the check boxes.
- The window opens on the section it was closed on, while the app runs; after a start, on
  Layout.
- Keyboard: Up/Down in the list change the section; Tab goes list, page, buttons; Enter is
  OK; a click on a check box's text toggles it, as today.
- Dark and light as the other dialogs of the app, the list included, on every Windows the
  app supports.

## Non-goals

- New options: no font, color or hotkey pages yet, and no new Layout switches (drive
  buttons, command line, function key buttons). Each is a later step and gets its page
  then. A section with nothing on it is not shown.
- A Help button (the app has no help).
- The button bar editor and the SSH servers list stay the dialogs they are.
- Remembering the last section in the settings file; resizing the window.
- A "Check now" button on Updates (it was in the mockup). **Help > Check for Updates...**
  does it, and its answer appears in the main window, behind a modal one.

## Anti-goals

- A change in what any option does, in its default, or in `RustCommander.ini`: a settings
  file written before this change reads the same after it, and the other way round.
- A frame that has to be edited in several places for each new page. Adding the Font page
  later should be: one entry in the list of pages, plus the page itself.
- Light controls in the dark theme that today's dialog does not have.

## Constraints

- Dialogs are built from in-memory templates in dialog units (`dialog::template`), Segoe UI
  9, themed through `DialogColors`, `WM_CTLCOLOR*` and, where the undocumented dark mode is
  active, `SetWindowTheme` (`DarkMode_Explorer`, `DarkMode_CFD`). No resource scripts, no
  new crate.
- Every window procedure runs under `crash::guard`.
- The SSH servers dialog (`server_dialog.rs`) already has an owner-drawn list box on the
  left that is dark on every Windows; the section list is drawn the same way.
- `MainWindow::show_settings` reads the values, runs the dialog and applies the
  differences after it returns. With Apply the applying happens while the window is open.
- `dialog.rs` is 900 lines; `window.rs` is 9,900 and is not to grow by more than the
  change needs.

## Approaches

1. **A frame dialog with a child dialog per page** (picked). The frame owns the section
   list, the title strip and the three buttons. Each page is a child dialog
   (`WS_CHILD | DS_CONTROL`, so Tab walks into it) with its own template and its own code
   to show the values and read them back. The pages to come are not alike (a color list, a
   key capture field), and this keeps each one's controls, ids and messages to itself.
   Cost: a child variant of the template helper and shared theming for the pages.
2. **One dialog with all controls, shown and hidden by section.** Least code today: the
   present template grows a list box and the controls get a section number. Dropped: every
   page shares one id space and one message handler, which is what the anti-goal about
   adding pages is against.
3. **Windows' property sheet.** Dropped: it is tabs along the top, not the list the user
   showed, and it has no dark theme.

## Decided

- Scope: the window and today's nine options (the user's choice).
- The layout: section list left, page right, OK / Cancel / Apply (the user's screenshot,
  less Help).
- My calls, open to correction: the section tree above; *Operation* as a heading that
  shows its first sub-section; Apply disabled until something changed; the last section
  kept only while the app runs; no "Check now" button; approach 1.

## Left to the builder

- The module layout. Suggested: a new `config_dialog.rs` (frame, page list) with the pages
  in it or under it, the old settings dialog removed from `dialog.rs`, and
  `MainWindow::show_settings` split so that one function applies a set of values and both
  OK and Apply call it.
- How a page is described (a trait, a struct of functions, an enum), as long as the frame
  does not know what is on a page.
- The window's size: one size for all pages, wide enough for the longest label on one
  line.
- The section list as an indented owner-drawn list box (no expand and collapse: the list
  is short) or a tree view, whichever is dark everywhere with less code.
- Tests: the logic without a window as unit tests (the page tree and what a heading
  shows, whether Apply is enabled, which values changed); a smoke script in `scripts/`
  that opens the window, walks the sections, changes an option on each page, applies and
  checks the panels and the INI, added to `smoke_all.ps1`.
- README: the *Ctrl+,* row and the places that say "settings (Ctrl+,)".
