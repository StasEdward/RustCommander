# Rust Commander

A fast dual-panel file manager for Windows, written in Rust on the native Win32 API
([windows-rs](https://github.com/microsoft/windows-rs)): no UI framework, no runtime, one small
executable. Its keyboard layout follows the classic two-panel file manager tradition (F3 view,
F5 copy, F6 move, F7 new folder, F8 delete, and so on). Its panels also show zip, 7z, tar and
RAR archives, the files of SSH servers, and consoles.

> Status: early development (version 0.1.0). Usable for daily navigation and file operations,
> but expect rough edges. See [Status and roadmap](#status-and-roadmap).

![Rust Commander: the button bar over two panels, marked files in the left one](docs/screenshot.png)

## Features

- **Two panels with tabs.** Each panel has its own tabs (Ctrl+T, Ctrl+W, Ctrl+Tab), with
  back/forward history per tab. Tabs are restored on the next start, and so is the window
  position, size and maximized state. A window saved on a monitor that is no longer there opens
  on the nearest one.
- **Fast listings.** A virtual list view, with folders read on worker threads, so folders with
  100,000+ entries stay responsive and the UI never waits for the disk. Panels refresh
  automatically when files change.
- **Copy and move (F5/F6) with an own engine.** A Total Commander style dialog: target with
  history, an "Only files of this type" mask, and "If the file exists" mode. OK starts the job,
  F2 puts it in a queue. Each job gets its own non-modal progress window with Pause/Resume and
  Cancel, so the panels stay usable while it runs. Conflicts ask per file: Overwrite, Skip,
  Overwrite all older, Rename, with an "all" variant for each. Errors can be retried or
  skipped. It is faster than Explorer's copy on many small files (see
  [docs/metrics.md](docs/metrics.md)).
- **Drag and drop** with the left mouse button, as in Total Commander. Drag files and folders
  between the panels, onto a folder row (it is highlighted), or in from Explorer and other
  programs. A drop opens the F5 dialog with the target filled in, or F6 with Shift held. A
  right-button drop from Explorer asks Copy here / Move here first. Dragged out to Explorer,
  the desktop or another program, the items are handled by that program. Items inside an
  archive or on a server can be dragged into the other panel only. Holding a drag over a
  taskbar button brings that window forward, as everywhere in Windows.

  <img src="docs/screenshots/drag-drop.png" alt="Three marked files dragged onto the Photos folder of the other panel, which is highlighted" width="49%"> <img src="docs/screenshots/drop-dialog.png" alt="After the drop: the Copy dialog with X:\Backup\Photos\ filled in" width="49%">

  *Left: three marked files dragged onto a folder of the other panel. Right: the drop opens the
  F5 dialog with that folder filled in.*

- **Files through the clipboard**, both ways with Explorer and any other program. Ctrl+C /
  Ctrl+X in a panel put the marked files (or the one under the cursor) on the clipboard the
  way Explorer does, so Ctrl+V in Explorer copies or moves them. Ctrl+V in a panel takes
  files copied or cut anywhere and, like a drop, opens the F5 dialog (F6 for cut files) with
  the panel's folder filled in. Cut files are moved by our own job, and the clipboard is
  emptied once it has started, as Explorer does. Items inside an archive or on a server
  cannot go to the clipboard.

- **Archives as folders.** Enter on a `.zip`, `.7z`, `.tar`, `.tar.gz`/`.tgz`,
  `.tar.bz2`/`.tbz2`/`.tbz` or `.tar.xz`/`.txz` opens it in the same tab like a folder;
  Ctrl+PgDn opens any file whose content is one of these formats. Inside, Enter runs a file,
  F3 views it and F4 edits it (from a private temp copy that is removed at exit), and F5
  extracts to the other panel with the copy engine (progress, pause, conflicts).
- **Zip, 7z and tar archives are writable** (tar.gz, tar.bz2 and tar.xz too). F5/F6 into an open
  archive adds files (F6 deletes the sources only after the archive is written), F6 out of one
  extracts and then removes what came out, F5/F6 within one copies or moves entries, F7 makes a
  folder, Shift+F6 renames and F8 deletes (after a confirmation: there is no Recycle Bin inside
  an archive). F4 on a file in an archive asks "Update ... in ...?" when the editor is closed and
  the file changed (for an editor that hands the file to a window already open, a box asks to
  click OK when done); exit asks about edits not saved yet. Each change writes a new archive into
  a temp file next to the old one and swaps it in with `ReplaceFileW`, so a failure or Cancel
  leaves the original as it was. What is not touched is copied as it is: zip entries, tar entries
  with their modes, owners and links, and whole compressed blocks of a 7z. A 7z block that loses
  a file is packed again, and a compressed tar is packed again as a whole, which takes longer. A
  file changed with F4 or replaced in a tar keeps its mode and owner. In
  a zip, overwriting an encrypted entry is always asked about: the new version is not encrypted.
  A 7z stays encrypted: files added to it get its password. RAR stays read-only; attributes and
  properties inside an archive are refused.
- **Packing (Alt+F5, Files > Pack...)** makes an archive of the marked files and folders (or
  the one under the cursor): zip, 7z, tar, tar.gz, tar.bz2 or tar.xz, with a compression
  level, a password for zip and 7z (AES-256; a 7z hides its names too) and "Move to the
  archive". It runs like a copy, with progress, pause, cancel and the F2 queue. A new archive
  is written beside its target and takes its name only when complete, so Cancel or an error
  leaves nothing behind; Move deletes the originals only then. Into an existing zip the files
  are added; an existing 7z or tar is replaced after a question (to add to it, open it and
  use F5).
- **Multi-Rename (Ctrl+M, Files > Multi-Rename...)** gives the marked files and folders (or the
  one under the cursor) new names by masks: `[N]` name, `[N2-5]` a part of it, `[E]`
  extension, `[C]` counter, `[YMD]` and `[hms]` the date and time of the file, with find and
  replace and a change of case. The new names are listed while you type; names that are
  taken, given twice or not allowed are red and nothing can be renamed until they are gone.
  Names can be swapped, and Undo takes everything back until the window is closed. An
  existing file is never overwritten. In a zip, 7z or tar all names change in one rewrite of
  the archive, without Undo.
- **RAR archives** (RAR 1.3 to RAR 7, solid or not) open the same way, read-only, with the
  pure Rust `rars` decoder. Enter on any volume of a set (`x.part2.rar`, `x.r00`) opens the
  whole set; a file split across volumes shows once with its full size, and when a volume is
  missing the rest still works. Password-protected RAR archives ask for the password (names
  encrypted: when you enter; only files encrypted: on Enter/F3/F4/F5); it is kept in memory
  while a tab shows the archive and never saved. Ctrl+PgDn opens a RAR self-extractor
  (`.exe`).
- **Encrypted zip and 7z** open the same way: zip entries encrypted with AES or ZipCrypto
  ask for the password on Enter/F3/F4/F5, a 7z with encrypted names asks when you enter it,
  one with encrypted data only when you open or extract a file. As for RAR, the password is
  kept in memory while a tab shows the archive and never saved.
- **Other file operations through the Windows shell** (`IFileOperation`): rename, delete to
  the Recycle Bin, new folder. Rename happens in place (Shift+F6, or click the name of a
  file, then once more after a pause): Enter or clicking elsewhere applies it, Esc cancels.
  Elevation dialogs work as in Explorer. The
  Explorer context menu is available too (right click, Shift+F10, Menu key).
- **Search** (Alt+F7). Searches by name masks (`*.rs;*.toml | target*`) and by content (UTF-8
  and UTF-16), with size, date and depth filters. It runs on several threads, about as fast as
  `fd` on a full system drive in our measurements (see [docs/metrics.md](docs/metrics.md)).
  Results can be opened in a panel as a tab.
- **Viewer** (F3): text and hex modes. It is memory-mapped, so large files open instantly, and
  it can open files that another program has open for writing. A file on a network share or
  a removable disk is read in the background: its window opens at once and fills in when the
  read ends, so a slow disk does not hold up the panels. The mouse selects (a double
  click selects a word), as do Shift+arrows; Ctrl+A selects all and Ctrl+C copies, in hex mode
  as hex digits. Markdown files (`.md`, up to 8 MB) open rendered: headings, emphasis, lists,
  code, links, quotes and tables, wrapped to the window, in the same monospace font; M shows
  the raw text and back. It opens where the last one was, with the same size, also after a
  restart. Other text files (up to 32 MiB) open in the built-in editor window, read only,
  with syntax colors (see below); binary and huge files stay in the viewer.
- **Hex editor** for dumps of microcontrollers and memory chips. F3 or F4 on an Intel HEX
  (`.hex`, `.ihx`) or Motorola S-record (`.mot`, `.srec`, `.s19`, `.s28`, `.s37`) file opens it
  as the memory it describes: real addresses, 16 bytes a row with their characters, gaps between
  the parts of an image shown as gaps (a bootloader and a settings page far apart do not cost
  megabytes of filler), checksums of the lines verified (a bad record is named by its line;
  the file then opens as text). F4 on a binary file edits its bytes (up to 64 MB). Type hex
  digits over a byte, or characters in the text pane (Tab switches panes); undo and redo; Ctrl+G
  goes to an address, Ctrl+F finds bytes (`DE AD BE EF`) or text (`"Boot"`), Ctrl+C / Ctrl+Shift+C
  / Ctrl+V copy as hex / text and paste over; Shift+arrows or the mouse select, and the status
  line shows the byte as 8/16/32 bits, the CRC-32 and sum of the selection and of the whole
  image, the start address and the size. Ctrl+S saves in the format the file had; Ctrl+Shift+S
  saves under another name and converts by the extension (`.bin`, `.hex`, `.mot`; a binary file
  asks for the address of its first byte). The right button opens a menu (fill a selection with
  a byte, and the rest). F3 on a binary file stays in the memory-mapped viewer (H: hex).
- **Built-in editor** (F4, Shift+F4 for a new file): a Scintilla control with Lexilla syntax
  colors for about 40 languages and config formats (C/C++, Rust, Python, JSON, YAML, TOML, INI,
  HTML, CSS, shell, SQL, Markdown, diff and more), chosen by the file name. **Logs** (`.log`,
  `.out`, `.trace`, `app.log.1`) get colors of their own for any program: times, levels, `[tags]`,
  paths, URLs, GUIDs, numbers, `key=value`, quoted text, and the text of a line with an error or
  a warning in it. The editor reads and writes UTF-8, UTF-16 and the ANSI code page (BOM and line
  endings are kept) and needs nothing installed. Besides the usual keys (Ctrl+S, Ctrl+Z/Y, the
  clipboard) it has: Ctrl+F / Ctrl+H, a find and replace dialog that stays open (match case,
  whole word, regular expressions with `\1` groups, wrap around, find next / previous, replace,
  replace all in one undo step, count), F3 / Shift+F3, Ctrl+G go to a line, Ctrl+D duplicate
  line, Ctrl+L delete line, Ctrl+Shift+Up/Down move line, Ctrl+/ (or Ctrl+Q) toggle line
  comment, Ctrl+U / Ctrl+Shift+U lower / upper case, Ctrl+Shift+W show spaces, tabs and line
  ends, Alt+Z word wrap, Ctrl+0 reset zoom. Enter keeps the indent, brackets show their pair,
  Tab / Shift+Tab indent the selection. The right button opens a menu with all of this, trimming
  trailing spaces, indentation guides and conversion of line endings (CR LF / LF / CR). Esc
  closes (it asks when there are unsaved changes). Files from archives, SSH and ADB are edited
  and put back the same way. Options → Edit/View: `builtin` (default) or the path of an
  external program (`notepad.exe` opens Notepad). Scintilla and Lexilla are vendored in `third_party/` (their license
  is in the folders).
- **Folder compare and synchronization.** Shift+F2 colors the entries of both panels by how
  they compare with the other side: only here (blue), newer (green), same time but another
  size (orange), older (dim); folders on both sides are compared with all their contents on
  a worker thread. Times within 2 seconds count as equal (FAT). It re-compares after a
  refresh and turns off when a panel leaves its folder. Ctrl+Shift+F2 synchronizes the two
  folder trees: it shows what goes each way, then copies the items that exist only on one
  side and the newer files in both directions with the copy engine. Nothing is deleted;
  files with the same time and another size are left alone.
- **File compare** (Ctrl+Shift+F3): two files side by side (mark two files in one panel, or mark one and put the cursor on the other, or use a file in each panel; `.hex`, `.mot` and `.bin` of the same firmware are compared by address, as images). Text files as a line diff
  (removed, added and changed lines highlighted, aligned with gaps), binary or very large
  files by offset in hex with the differing bytes highlighted (H switches). N / Shift+N jump
  to the next / previous difference. The two marked files of a panel are compared, or the
  file under the cursor in each panel (or the one with the same name in the other panel).
- **Command line** under the panels. `cd` changes the panel folder; other commands run in it.
  A folder typed alone opens in the active panel too, as in Total Commander: a share such as
  `\\10.20.150.22\c$` or a full path such as `D:\Work` (Shift+Enter runs it instead).
  History is kept between sessions. Typing in a panel goes to the command line.
- **Drive bar** with drive icons. A drive button (or Alt+F1/F2) opens, as in Total
  Commander, the folder the other panel shows on that drive, else the panel's last folder
  there; the drive the panel already shows goes to its root. A right click on a drive
  button shows the drive's Explorer context menu (Properties, Eject, Format, ...). The
  network button opens the network in the panel: its computers (found by network
  discovery, of connected network drives, and visited this session), then a computer's
  shares (`c$` included), then the share's folders; `..` climbs back. `cd \\computer`
  goes straight to a computer.
  The `ssh` button opens SSH servers and consoles (below). An info bar shows the drive label
  and free space and has `\` and `..` buttons. A row of F-key buttons is at the bottom.
- **Button bar** under the menu, as in Total Commander: one click opens a folder or starts a
  program. Drop files, folders, programs or shortcuts on it from a panel, Explorer or the
  desktop to add buttons, drag a button to move it, right-click to edit or delete it. A
  button holds a program with parameters (`%P%N` the file under the cursor, `%T` the other
  panel's folder, `%S` the marked files) and start path, `cd <folder>`, or a command of the
  app. Configuration > Import Total Commander Button Bar takes over the buttons of
  `default.bar`; Show > Button Bar hides the bar.
- **Files on SSH servers.** `ssh` button > a server > Files shows the server's files in a tab of
  the panel, over SFTP:
  - F5 and F6 copy and move both ways, and within the server, with the copy engine. An upload
    replaces a file only once it is whole, so a broken connection leaves the old one.
  - F3 views a file, F4 edits it and offers to put the changed file back, Enter opens a
    temporary copy. F7, Shift+F6 and F8 work too; a server has no Recycle Bin, so F8 always
    asks. F11 opens a console in the folder.
  - `nas:/etc` is a path like any other, in the command line and in the F5 dialog. The Attr
    column shows the permissions (`755`).
  - Tabs with servers are restored on the next start, and Ctrl+R connects them.
  - Search, folder compare and sizes, attributes and the Explorer menu are not available there.
- **Consoles in tabs.** The same button opens a console on a server, PowerShell or cmd, in a tab
  of the panel. It is a full terminal (colors, `vim`, `htop`, 10,000 lines of history). All keys
  go to the program in it but [a few](#in-a-console). The × on the tab or Ctrl+Shift+W closes
  it, and asks first if its program still runs. The buttons of the button bar work there too.
  It needs Windows 10 version 1809 or later.
- **Android devices over ADB.** The `adb` button lists the connected devices; a device > Files shows
  its files in a tab of the panel, a device > Console opens `adb shell` in a tab. Files work like those
  of an SSH server (F3 view, F4 edit and put back, F5/F6 copy and move both ways, F7, Shift+F6, F8; F11
  opens a shell in the folder), and `adb-<serial>:/sdcard` is a path like any other. The panel starts in
  `/sdcard`. It talks to the ADB server (`127.0.0.1:5037`) itself and starts it with `adb.exe` when it is
  not running. `adb.exe` is looked for in Configuration > Options > Edit/View, `RUSTCOMMANDER_ADB`, the
  `PATH`, and the Android SDK (`ANDROID_HOME`, Android Studio's folder). The device must have USB
  debugging on and have allowed the computer. Only what the `shell` user may reach is shown; setting a
  file's time works where the device's `touch` can.
- **SSH connections** are made by Windows' own `ssh.exe` (the OpenSSH Client), so your keys and
  settings work. The `ssh` button lists the hosts of `~/.ssh/config`; `ssh` > Servers... adds
  servers of your own. A password is asked for once for each connection and never saved. An
  unknown server is asked about, and one whose key has changed is refused.

  <img src="docs/screenshots/ssh.png" alt="A cmd console in a tab of the left panel, and the files of the server nas in the right one" width="70%">

  *Left: a console in a tab. Right: files on the server `nas`.*

- **Marking:**
  - Insert, Space, Shift+arrows.
  - Right mouse button, as in Total Commander: a click marks or unmarks the file, dragging
    marks every row passed over, holding the button for half a second opens the Explorer
    context menu.
  - Select/unselect by mask (Num+ / Num-), invert, same extension.
  - Copy names or paths to the clipboard.
  - Quick filter (Ctrl+S).
  - Folder sizes (Alt+Shift+Enter); sorted by Size, folders then follow their computed size.
- **Extensions in their own column or after the name.** By default a file's extension is
  shown apart, in the Ext column. *Show file extensions directly after the file name* on the
  Display page of the configuration window (Ctrl+,) shows whole names (`report.pdf`) in the Name column instead, as in Total
  Commander: the Ext column goes, and a narrow Ext title stays at the right end of the Name
  header for sorting by extension.
- **Hidden and system entries stand out**, as in Total Commander: gray text, a dimmed icon
  and a red "!" on it. Ctrl+H hides them; system files have their own switch (Show > System
  Files).
- **Dark and light theme.** Follows Windows or can be set by hand. Dark menus, scroll bars and
  title bar use undocumented uxtheme functions where available. Where they are not (before
  Windows 10 1903, such as Windows Server 2016), the panels paint their own dark column
  headers and scroll bars, and the menu bar is dark too. Before Windows 11 the panels also
  paint their cursor row and the lines between their columns, which Windows 10 leaves light
  or out even in its dark mode. Where Windows cannot
  make the title bar dark either (before Windows 10 1809), the main window paints its own
  title bar and borders; the popup menus stay light there. To see on a newer Windows what
  an older one gets, start the app with `RUSTCOMMANDER_AS_BUILD` set to that build
  (`14393` for Windows Server 2016).
- **Your fonts and colors.** *Configuration > Options* (Ctrl+,) has a Font page (the font of the
  file lists, and the monospace font of the viewer, the file compare and the consoles) and,
  on its Color page, nine colors of the panels for each of the two themes. They are kept in
  `RustCommander.ini`, only what differs from the defaults; all colors of a theme can be set
  there by hand:

  ```ini
  [Fonts]
  List=Segoe UI,11
  Mono=Cascadia Mono,10,bold

  [Colors.Dark]
  ListBg=#101418
  Marked=#FFD75F
  ```

- **Your keys.** The Hotkeys page of the same window gives any command of the app other keys: choose
  the command, press the combination in the Key field, then Assign. The page says which command
  has a key already, and Assign takes it from there. Menus and the bottom row show the new keys.
  The changed ones are kept in `RustCommander.ini`; a line holds all keys of its command, and an
  empty one leaves it without:

  ```ini
  [Hotkeys]
  cm_PackFiles=Alt+F5 | F9
  cm_Copy=
  ```

  The built-in editor (`ed_Find`, `ed_Save`...) and the hex editor (`hx_GoTo`...) are on the same
  page. Their keys are their own: Ctrl+S may save in the editor and filter in the panels. Help >
  Keyboard Shortcuts shows the keys as they are now.

- **Per-monitor DPI aware** (Per-Monitor V2), and long paths (`\\?\`) are supported.
- **Portable:** settings are stored in `RustCommander.ini` next to the exe. If that folder is
  not writable, the app uses `%APPDATA%\RustCommander`. Settings saved by earlier versions
  (named StasevCommander) are copied over on the first start.
- **Updates from GitHub Releases.** A few seconds after start (at most once a day) the app
  asks GitHub for its releases; a newer one shows a banner above the command line with
  *What's new*, *Open on GitHub* and ×. The GitHub button opens the release in your
  default browser. Download and install it manually. The app never downloads or replaces
  its executable. While it runs the app does not look again: *Help > Check for Updates...*
  checks at once. *Configuration > Options* turns the startup check off. Only official
  release builds check automatically. (Earlier versions replaced their exe themselves; the
  `RustCommander.old.exe` such an update left next to the app is deleted at start.)

## Requirements

- Windows 10 version 1703 or later, or Windows 11, x64.
- To build:
  - Rust 1.93 or newer. Development uses the latest stable release.
  - The MSVC toolchain: Visual Studio Build Tools with the "Desktop development with C++"
    workload, which includes the Windows SDK. The resource compiler (`rc.exe`) from the SDK is
    needed to embed the manifest and icon.

## Building

```powershell
git clone <repository-url>
cd RustCommander
cargo build --release
```

Or run `build.cmd` (double-click works) / `.\build.ps1` from the repository root. It finds
`cargo`, builds the release exe and prints its path, size and version. Options: `-Check`
(clippy + tests first), `-Debug` (debug build), `-Run` (start the exe afterwards).

The executable is `target\release\RustCommander.exe`. It is a single file with no installer;
copy it anywhere and run it.

The repository contains `.cargo/config.toml`, which links the C runtime statically
(`+crt-static`). The exe then has no dependency on the Visual C++ Redistributable:

```toml
[target.x86_64-pc-windows-msvc]
rustflags = ["-C", "target-feature=+crt-static"]
```

Other useful commands:

```powershell
cargo test --workspace                          # unit tests (core logic, no windows needed)
cargo clippy --workspace --all-targets -- -D warnings
cargo build --profile release-small             # size-optimized build for comparison
powershell -File scripts\check.ps1              # clippy + tests
powershell -File scripts\smoke_all.ps1          # UI smoke tests (see below)
```

The UI smoke tests in `scripts\` start a build from `target\m4\release`
(`cargo build --release --target-dir target\m4`) and drive it with window messages. They work
only in `%TEMP%`, and they back up and restore the INI file. Leave the mouse and keyboard alone
while they run: a window that loses the focus fails some checks. `smoke_all.ps1` runs the main
ones; `smoke_server.ps1` also needs a test SSH server, as its first lines explain.

## Releases

Every push to `main` (normally a merged pull request), unless it changes only the product page in
`site/`, runs the
[Build and release](.github/workflows/release.yml) workflow: clippy, tests, a static-CRT release
build, then a new tag and a GitHub Release with `RustCommander-vX.Y.Z-windows-x64.zip`
(exe, README, LICENSE) and its SHA-256 checksum. Download builds from the
[Releases](../../releases) page. Once SignPath is set up, the exe is code-signed before it is
packaged (see [Code signing policy](#code-signing-policy)).

The version is bumped automatically: the patch number of the latest `vX.Y.Z` tag plus one.
To bump the minor or major version, raise `version` in `[workspace.package]` of the root
`Cargo.toml` in a pull request; a higher Cargo.toml version wins. Nothing is committed back
to the branch, so the version in the repository is the floor, and the tags are the record.
Pull requests get the same checks and build, with the exe attached to the run as an artifact.

## Keyboard shortcuts

These are the defaults; *Configuration > Options > Hotkeys* changes them. Fixed are plain letters
and digits, the arrows, Home, End, PgUp, PgDn, Enter, Space, Backspace, Esc, Tab and Insert on their
own, Alt and Ctrl+Alt with a letter, what Windows uses itself (Alt+F4), and the keys of the
consoles, the viewer and the dialogs.

| Key | Action |
|---|---|
| Tab | Switch panel |
| Enter | Open folder / file (runs the command line if it has text) |
| Backspace, Ctrl+PgUp | Parent folder |
| Ctrl+PgDn | Open the file under the cursor as an archive |
| Ctrl+\ | Root of the drive |
| Alt+Left / Alt+Right | Back / forward |
| Alt+F1 / Alt+F2 | Drive menu for the left / right panel (SSH and consoles too) |
| F3 | View file (on a folder: calculate its size) |
| F4 | Edit file in the built-in editor (or the external one set in Options) |
| Shift+F4 | New file: asks for a name, creates the file if needed, opens it in the editor |
| F5 | Copy |
| Alt+F5 | Pack into an archive |
| F6 / Shift+F6 | Move / rename |
| Ctrl+M | Rename many files by masks (Multi-Rename) |
| F7 | New folder |
| F8, Del / Shift+Del | Delete to Recycle Bin / delete permanently (on a server: always permanently) |
| Ctrl+C / Ctrl+X / Ctrl+V | Copy / cut files to the clipboard / paste files from it (F5 or F6 dialog) |
| F11 / F12 | Open cmd / PowerShell in the current folder (on a server: a console there) |
| Alt+F7 | Search |
| Shift+F10, Menu key | Explorer context menu |
| Alt+Enter | Properties |
| Insert, Space | Mark / unmark |
| Num+ / Num- | Select / unselect group by mask |
| Num* | Invert selection |
| Ctrl+A, Ctrl+Num+ / Ctrl+Num- | Select all / unselect all |
| Alt+Num+ | Select all files with the same extension |
| Ctrl+S | Quick filter |
| Ctrl+Alt+letters | Quick search by name |
| Ctrl+F3 ... Ctrl+F6 | Sort by name / extension / date / size (again: reverse) |
| Ctrl+H | Show / hide hidden files (system files: Show > System Files) |
| Ctrl+R | Refresh (connects to the server of a restored tab) |
| Ctrl+L | Calculate occupied space |
| Alt+Shift+Enter | Calculate sizes of all folders (sorted by Size: folders by that size) |
| Shift+F2 | Compare the panels' folders (again: off) |
| Ctrl+Shift+F2 | Synchronize the panels' folders |
| Ctrl+Shift+F3 | Compare two files by content |
| Ctrl+U | Swap panels |
| Ctrl+T / Ctrl+W | New tab / close tab (so does a middle click on it) |
| Ctrl+Tab / Ctrl+Shift+Tab | Next / previous tab |
| Ctrl+Enter / Ctrl+Shift+Enter | Put name / full path into the command line |
| Ctrl+Down | Command line history |
| Shift+Enter (in the command line) | Run in a console that stays open |
| Ctrl+, | Configuration |
| F1 | About (with diagnostics for bug reports) |
| F10, Alt | Menu |

### In a console

Every other key goes to the program in the console, Ctrl+W included.

| Key | Action |
|---|---|
| Ctrl+Tab / Ctrl+Shift+Tab | Next / previous tab |
| Ctrl+`` ` `` | Other panel |
| Ctrl+Shift+W | Close the console |
| Ctrl+Shift+C, Ctrl+Insert | Copy the selected text |
| Ctrl+Shift+V, Shift+Insert | Paste |
| Shift+PgUp / Shift+PgDn | Scroll through the history |
| Enter, when the program has ended | Start it again |

### In the viewer

| Key | Action |
|---|---|
| Tab, H | Text / hex |
| M | Markdown rendered / raw text (`.md` files) |
| Shift+arrows, Shift+PgUp / PgDn / Home / End | Select |
| Ctrl+A | Select all |
| Ctrl+C, Ctrl+Insert | Copy the selected text |
| Esc, F3 | Close |

## Project structure

```
crates/
  sc-core/    UI-independent logic, unit-tested: paths, listing, sorting, panel model,
              masks, search engine, content matching, folder sizes, INI settings,
              command line parsing, directory watcher, copy engine, archives, SFTP client,
              button bar
  sc-shell/   Windows shell COM wrappers: IFileOperation, context menu, drag and drop,
              files on the clipboard, shortcuts, COM apartment
  sc-scintilla/ Scintilla + Lexilla compiled in (syntax-colored text control)
  sc-app/     The executable: main window, panels, tabs, menus, dialogs, viewer, search
              window, drive bar, button bar, consoles, SSH connections, command line,
              dark mode
resources/    Application manifest (Common Controls v6, Per-Monitor V2 DPI, long paths)
              and resource script
scripts/      Check and UI smoke test scripts (PowerShell)
.github/      CI and release workflow
docs/         Implementation plan and design decisions (PLAN.md), measurements (metrics.md)
```

## Status and roadmap

Done:
- Two panels with navigation and tabs.
- File operations and the Explorer context menu.
- Directory watching.
- Search.
- Viewer (with selection and copying) and external editor.
- Quick filter and folder sizes.
- Command line, menu bar, drive bar, button bar.
- Files on SSH servers; consoles in the panels' tabs.
- Dark theme; configurable fonts and colors.
- Browsing zip, 7z, tar and RAR archives, RAR volume sets, passwords of RAR, zip and 7z.
- Writing into zip, 7z and tar archives: copy, move, new folder, rename, delete, F4 save-back.
- Packing new zip, 7z and tar archives (Alt+F5).
- Folder compare and synchronization; file compare (text and hex).
- Multi-Rename (Ctrl+M) on disk, with Undo, and in zip, 7z and tar archives.
- Configurable hotkeys.

Planned or not done yet:
- NTFS MFT/USN-based instant search index.
- FTP, checksums.

## Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by
[SignPath Foundation](https://signpath.org).

Release builds are signed by the [release workflow](.github/workflows/release.yml) from this
repository's source, on GitHub-hosted runners, once SignPath signing is set up for the
repository; each release's notes say whether its exe is signed. Earlier releases (up to the
first signed one) are not signed. How it works: [docs/code-signing.md](docs/code-signing.md).

Team roles:
- Committers and reviewers: [StasEdward](https://github.com/StasEdward) (owner). Changes from
  anyone else come as pull requests and are reviewed before they are merged.
- Approvers (each signing request is approved by hand in SignPath):
  [StasEdward](https://github.com/StasEdward).

Privacy policy: this program will not transfer any information to other networked systems
unless specifically requested by the user or the person installing or operating it, with one
exception: release builds ask GitHub (`api.github.com`) for the list of this project's
releases a few seconds after start, at most once a day, to offer updates. The request carries
no information about the user, the computer or its files: only the user agent
`RustCommander/<version>`, and GitHub sees the address it comes from. *Configuration > Options >
Check for updates at startup* turns it off. Connections to SSH servers, network shares and
other computers are made only when the user opens them.

## License

This project is licensed under the MIT License. See [LICENSE](LICENSE) for details.
