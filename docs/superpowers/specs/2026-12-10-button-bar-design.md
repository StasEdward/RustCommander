# Button bar (design, approved 2026-12-10)

## Intent
A bar of quick-access buttons under the menu and above the drive bars, as in Total
Commander: one click opens a folder or starts a program. Buttons can be edited, moved, and
added by dragging from a panel, Explorer or the desktop.

## Behaviour (approved)
- One bar over the full window width. `Show > Button Bar` hides it. Buttons that do not fit
  go into a `>>` menu at the right end.
- **Click.** `cd <folder>` opens the folder in the active panel; a `cm_...` command does what
  our menu item or F-key does; anything else starts a program with its parameters and start
  path, in a normal, minimized or maximized window.
- **Parameters** as in TC: `%P` / `%T` source / target folder (with a trailing `\`), `%N` /
  `%M` the file under the cursor there, `%O` / `%E` its name and extension, `%S` the marked
  files, `%P%S` the same with full paths, `%%` a percent sign. `%NAME%` is an environment
  variable.
- **Adding.** A file, folder or shortcut dropped on the bar becomes a button where the
  insertion mark shows. A drop always adds; it never opens the file with a button's program.
- **Moving.** A button is dragged along the bar with the left mouse button.
- **Right click:** Edit, Delete, Add Button, Add Separator, Import, Hide.
- **Editor** with TC's fields: the strip of buttons, command, parameters, start path, icon
  (Windows' icon picker), tooltip, window state.
- **Import from Total Commander** appends the buttons of `default.bar`: every folder and
  program, and those `cm_` commands we have. The others are skipped and counted.
- Stored in `[ButtonBar]` of `RustCommander.ini`.

## Non-goals
Opening a file with the program of the button it is dropped on, nested bars (`.bar`
buttons), a vertical bar, icon size setting, removing a button by dragging it off.

## Approaches
- **Own child window painted in our theme, an OLE drop target (chosen).** Same look as the
  drive bar, full control over dragging, one drop mechanism with the panels.
- The Windows toolbar control: poor in the dark theme, and its built-in button dragging
  (Shift/Alt) and customize dialog do not fit this.
- Painted by the main window like the drive bars: no window for tooltips and drops.

## Builder's calls
- Our commands carry TC's `cm_` names, so an imported button needs no translation.
- Nothing on the UI thread touches a disk: icons, shortcuts and dropped paths are read by
  worker threads.
- A dropped `.lnk` is resolved to its target, arguments and icon, so the button outlives it;
  a shortcut without a file target (Store app) is kept as the `.lnk`.
- Items inside an archive, and temporary files an archiver hands over, are refused: the
  button would point at nothing.
- The drop reports "link" (or copy) to its source, never move: nothing is deleted.
