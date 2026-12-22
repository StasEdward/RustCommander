# Rust Commander - Implementation Plan

Dual-panel file manager for Windows x64, written in Rust on top of the raw `windows` crate (windows-rs).
Priorities, in order: responsiveness, small binary, feature set.

Status (2026-12-22): M0 to M4 are done, and M5 but for the MFT/USN index; what came after is at the end
of section 5. Not done yet: the MFT/USN index, FTP, checksums. The repository folder was empty when this
plan was written (2026-12-07).

---

## 1. Key decisions and honest risks

| Decision | Why | Risk / cost |
|---|---|---|
| Raw `windows` crate, no UI wrapper | Smallest binary, full control, no extra abstraction layer | A lot of `unsafe`, manual message routing, manual layout, manual DPI handling. Expect the UI layer to be the slowest part to write. |
| `windows` (not `windows-sys`) | COM is required (IFileOperation, IContextMenu, IShellItem); `windows` has COM interface wrappers | Longer compile times than `windows-sys`. Keep the enabled feature list minimal. |
| Virtual ListView (`LVS_OWNERDATA`) | Directories with 100k+ entries stay instant; the control only asks for visible rows | Sorting, selection and focus state must be kept in our own model, not in the control. |
| Native Tab Control per panel | Native look, almost zero size cost | Tab control has no built-in close buttons or drag-reorder; those are custom work. |
| `IFileOperation` for copy/move/delete | Correct Recycle Bin, conflict dialogs, elevation prompts, undo integration | Shows Explorer's own progress UI, not ours. A custom engine can come later if needed. |
| Core crate separate from UI crate | Core is testable without a window; UI stays thin | Need a clean message boundary (channels) between worker threads and the UI thread. |
| Common Controls v6 via embedded manifest | Required for modern visuals and some ListView features | Without the manifest the app silently gets v5 controls. Must be in place from day one. |

Things that are easy to get wrong early and expensive to fix later:
- Long paths: use wide strings everywhere and the `\\?\` prefix where APIs need it. Never use `MAX_PATH` buffers.
- DPI: declare Per-Monitor V2 in the manifest and scale all layout from `GetDpiForWindow`. Retrofitting DPI is painful.
- Threading: the UI thread must never touch the disk (except trivially cached data). All enumeration happens on worker threads and results are posted back with `PostMessageW` + a channel.
- COM apartments: UI thread is STA (`CoInitializeEx(COINIT_APARTMENTTHREADED)`); worker threads that use shell COM need their own initialization.

### 1.1 Target OS: Windows 10 and Windows 11

- Minimum: Windows 10 version 1703. Per-Monitor V2 DPI awareness was introduced in 1703; `GetDpiForWindow` needs 1607. Test on 22H2, the last Windows 10 release.
- Do not call Windows 11-only APIs unconditionally (for example Mica/backdrop attributes via `DwmSetWindowAttribute`, Win11 context menu specifics). If used later, load them at runtime (`GetProcAddress` or check the `HRESULT`) and fall back silently.
- Long paths beyond 260 chars: rely on `\\?\` prefixes, not on the `LongPathsEnabled` registry setting, which is off by default on both OS versions.
- Windows 10 reached end of support in October 2025 (paid Extended Security Updates exist), so many installs no longer get updates; this is a support decision, not a technical blocker.

### 1.2 Dark theme (built in from M0)

Win32 has no official dark mode for classic controls. Part of what is needed is documented, part relies on undocumented `uxtheme.dll` exports that Explorer, Notepad++ and others use. Rule: every undocumented call is optional, resolved at runtime, and failure means "stay light for that element", never a crash.

| Element | Mechanism | Documented? | Fallback |
|---|---|---|---|
| Title bar | `DwmSetWindowAttribute(DWMWA_USE_IMMERSIVE_DARK_MODE = 20)` | Yes, on Win11 and Win10 20H1+ | Win10 1809-1909: same call with attribute value 19 (undocumented). Older: light title bar. |
| System setting | Registry `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\AppsUseLightTheme`, re-read on `WM_SETTINGCHANGE` with `"ImmersiveColorSet"` | Registry value is not formally documented but stable and widely used | Treat as light if missing. |
| Our own painting (panels background, splitter, path bar, status bar, custom tabs) | Own palette, `WM_ERASEBKGND`, `WM_CTLCOLOR*`, custom draw | Yes | None needed. |
| ListView rows | `ListView_SetBkColor` / `SetTextBkColor` / `SetTextColor` + `NM_CUSTOMDRAW` for selection colors | Yes | None needed. |
| ListView / window scrollbars | `SetWindowTheme(hwnd, L"DarkMode_Explorer", NULL)` | Function documented; theme class name undocumented | Light scrollbars inside a dark list. Cosmetic only. |
| ListView header | `SetWindowTheme(header, L"DarkMode_ItemsView", NULL)` + `NM_CUSTOMDRAW` for text color | Class name undocumented | Fully owner-drawn header (custom draw for background + text). |
| Tab Control | `TCS_OWNERDRAWFIXED` + `WM_DRAWITEM`, plus subclass to paint the empty strip area | Yes | None needed (no native dark tab theme exists). |
| Context menus, our popup menus | `SetPreferredAppMode` (ordinal 135, Win10 1903+), `AllowDarkModeForWindow` (133), `FlushMenuThemes` (136), `RefreshImmersiveColorPolicyState` (104) | No, undocumented ordinals | Light menus. On 1809 ordinal 135 is `AllowDarkModeForApp` with a different signature: only call on build >= 18362. |
| Edit boxes, combo boxes, buttons in our dialogs | `SetWindowTheme(..., L"DarkMode_CFD" / L"DarkMode_Explorer")` + `WM_CTLCOLOREDIT` / `WM_CTLCOLORBTN` | Class names undocumented | Owner-drawn buttons/checkboxes if they look wrong; plain edits with our colors via `WM_CTLCOLOREDIT`. |
| Shell-owned UI: `IFileOperation` progress/conflict dialogs, Explorer context menu extensions, file pickers | Owned by Windows | n/a | Follows the system theme or stays light. We cannot control it. |

Notes:
- Undocumented ordinals have been stable since 1903 [Likely], but Microsoft can change them in any update. Gate them by `RtlGetVersion` build number and keep a "disable undocumented dark mode" switch in settings.
- Modes: `system` (default), `light`, `dark`. Switching at runtime must repaint everything without restart: one `Theme` struct (colors, brushes, fonts) owned by the UI, broadcast via a private `WM_APP_THEMECHANGED`.
- Colors live in the settings file so users can tune them, TC-style.

### 1.3 Other decisions (2026-12-07)

- File operations: F5/F6 use an own TC-style copy engine and queue (done: dialog, background windows, pause, F2 queue, conflicts); F8/Del, rename and new folder still use `IFileOperation`. A speed limit is not planned yet.
- Hotkeys: follow Total Commander defaults (F3-F8, Alt+F7, Ctrl+T/W, Ctrl+Tab, Insert/Space selection, Num+/Num-, Ctrl+R refresh, Ctrl+Q quick view later). The hotkey table can be remapped on the Hotkeys page of the configuration window (done 2026-12-22).
- Portable mode: settings file next to the exe (`RustCommander.ini` or `.toml`). If that folder is not writable (for example under `Program Files`), fall back to `%APPDATA%\RustCommander` and show the active path in About.

---

## 2. Workspace layout

```
RustCommander/
  Cargo.toml              # [workspace]
  crates/
    sc-core/              # no UI: fs listing, sorting, search engine, path utils
    sc-shell/             # Windows shell helpers: icons, context menu, IFileOperation (COM)
    sc-app/               # binary: windows, controls, message loop, panels, tabs
  resources/
    app.manifest          # Common Controls v6, PerMonitorV2 DPI, UTF-8 code page
    app.rc                # icon, version info, manifest reference
  PLAN.md
```

- `sc-core` depends only on `windows` features for file APIs (`Win32_Storage_FileSystem`, `Win32_Foundation`). Unit-testable.
- `sc-shell` holds all COM code, so `unsafe` COM handling lives in one place.
- `sc-app` is the only crate with `#![windows_subsystem = "windows"]`.
- Resource compilation: `embed-resource` crate in `sc-app/build.rs` (build-time only, no runtime cost).

Dependency policy: every new runtime crate must justify its size. Allowed candidates: `memchr` (fast content search). Avoid `rayon`, `tokio`, `regex` unless measured need; use `std::thread` + `std::sync::mpsc`.

---

## 3. Build profile for speed and size

```toml
[profile.release]
opt-level = 3          # speed first; try "s"/"z" later and compare size vs speed
lto = "fat"
codegen-units = 1
panic = "abort"
strip = "symbols"
debug = false

[profile.release-small]  # optional comparison profile
inherits = "release"
opt-level = "z"
```

- Link statically against the CRT: `.cargo/config.toml` with `rustflags = ["-C", "target-feature=+crt-static"]` for `x86_64-pc-windows-msvc`. Removes the VC++ runtime dependency; costs some KB.
- Track binary size in every milestone (see section 6). Target: under 1 MB for M1 [Unsure: realistic for raw windows-rs + LTO, but must be measured, not assumed].
- Do not use `upx`-style packers: they trigger antivirus false positives and slow startup.

---

## 4. Architecture

### 4.1 Threads
- **UI thread**: message loop, all window/control calls, owns the panel models.
- **Listing worker** (one per active load request): enumerates a directory with `FindFirstFileExW(FindExInfoBasic, FIND_FIRST_EX_LARGE_FETCH)`, sends batches back. Each request carries a generation id so stale results from a previous navigation are dropped.
- **Search workers**: pool of N threads (N = logical cores, capped) walking the tree, streaming matches.
- **Watcher**: `ReadDirectoryChangesW` on the directory of each visible tab (later milestone).

Cross-thread delivery: worker pushes into an `mpsc::Sender`, then `PostMessageW(hwnd, WM_APP_*, ...)` to wake the UI thread, which drains the channel. Batching (for example every 2,000 entries or 30 ms) prevents message floods.

### 4.2 Panel model (per tab)
```
TabState {
  path: WidePath,
  entries: Vec<Entry>,      // raw listing
  view: Vec<u32>,           // sorted/filtered indices into entries
  sort: SortSpec,
  selection: BitSet,        // our own selection, not the control's
  focus: usize,
  scroll_top: usize,
  history: Vec<WidePath>, history_pos: usize,
}
Entry { name: Box<[u16]>, size: u64, mtime: FILETIME, attrs: u32, icon_idx: OnceCell<i32> }
```
The ListView in `LVS_OWNERDATA` mode answers `LVN_GETDISPINFOW` from `view`. Switching tabs swaps the model and calls `ListView_SetItemCountEx` - no re-enumeration.

### 4.3 Icons
- System image list via `SHGetFileInfoW(SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES)` keyed by extension: fast, no disk access.
- Per-file icons (exe, ico, lnk) resolved lazily on a worker thread, only for visible rows.

### 4.4 Shell integration (sc-shell)
- Context menu: `SHParseDisplayName` -> `IShellFolder::GetUIObjectOf` -> `IContextMenu` (+ `IContextMenu2/3` message forwarding for submenus like "Send to").
- File operations: `IFileOperation` with `IShellItemArray`. Runs on a dedicated STA thread so the UI stays responsive.

### 4.5 Search engine (sc-core::search)
- Input: root(s), name mask(s) (wildcard, later optional regex), size range, date range, attributes, optional content string (case-sensitive / insensitive, UTF-8 and UTF-16LE).
- Walk: work-stealing queue of directories shared by N threads; each uses `FindFirstFileExW` with `FIND_FIRST_EX_LARGE_FETCH`.
- Content match: read files in 1 MB chunks with overlap, `memchr::memmem` finder. Skip files over a configurable size and known binary types if the user chooses.
- Streaming: matches go to the UI in batches; results panel is another virtual ListView, usable while the search runs. Cancel via `AtomicBool`.
- Later: NTFS MFT / USN journal index (`FSCTL_ENUM_USN_DATA`) for instant name search. Needs admin rights - optional elevated helper process, not the main app.

---

## 5. Milestones

Each milestone ends with a release build, size measurement, and the acceptance checklist below.

### M0 - Skeleton and build pipeline (small)
- Workspace, three crates, release profile, static CRT, manifest + resources embedded.
- Main window with `WM_SIZE` layout, PerMonitorV2 DPI handling, clean shutdown.
- Theme infrastructure: `Theme` struct (light/dark palettes, brushes, fonts), system-setting detection and `WM_SETTINGCHANGE` handling, dark title bar, runtime loader for the undocumented uxtheme ordinals with build-number gating.
- Settings file loader with portable-mode path resolution (exe folder, else `%APPDATA%`).
- **Accept:** title bar and client area switch between light and dark live when the Windows setting changes, on both Win10 22H2 and Win11; forcing the undocumented loader to fail leaves the app working in light mode; window opens, resizes and moves between monitors with different DPI without blur; Common Controls v6 active (check visual style); release exe size recorded; `cargo clippy` clean.

### M1 - Two panels with navigation (largest UI milestone)
- Two virtual ListViews (report view: Name, Ext, Size, Date, Attr), splitter between them.
- Async directory listing with generation ids; ".." entry; Enter/Backspace navigation; drive selector (`GetLogicalDrives`); path bar per panel.
- Sorting by column click (in model), Tab switches active panel, keyboard selection (Insert, Space, Shift+arrows, Ctrl+A, Num+/Num-).
- System icons by extension.
- Dark mode for everything in this milestone: ListView rows and selection, header (theme or owner-draw), scrollbars, path bar, drive selector, splitter, status bar.
- **Accept:**
  - In dark mode no white flashes on startup, resize, or navigation; no light controls except documented fallbacks.
  - Folder with 100,000 files: first rows visible in < 200 ms on SSD; scrolling stays smooth; UI never freezes during load [targets, to be measured].
  - Navigating away mid-load shows the new folder, no stale entries.
  - Paths longer than 260 chars open correctly.
  - Network path (UNC) that times out does not freeze the UI.
  - Idle CPU ~0%; memory for 100k entries recorded.

### M2 - File operations and shell integration
- F5 copy, F6 move/rename, F7 new folder, F8/Del delete to Recycle Bin (Shift+Del permanent) via `IFileOperation`.
- Explorer context menu on right-click (dark via `SetPreferredAppMode` where available, light otherwise).
- Directory watcher (`ReadDirectoryChangesW`) refreshes the visible list.
- **Accept:** operations on 1,000 files behave like Explorer (conflict dialog, UAC prompt for protected folders); context menu shows third-party extensions (7-Zip etc.) and they work; external changes appear within ~1 s.

### M3 - Tabs per panel
- Tab Control above each ListView, owner-drawn for both themes; Ctrl+T new tab, Ctrl+W close, Ctrl+Tab cycle; middle-click close (custom hit-test); a × on every tab but the only one with files.
- Per-tab state as in 4.2 (path, sort, selection, scroll, history); Alt+Left/Right history.
- Session save/restore (tabs and paths) to the settings location (portable: next to the exe).
- **Accept:** switching tabs is instant (no re-enumeration of unchanged folders); 50 open tabs do not noticeably raise idle CPU; restart restores all tabs, including scroll position.

### M4 - Enhanced search
- Search dialog (Alt+F7): root, mask list, size/date/attribute filters, content text with case option, max depth, "skip hidden/system".
- Parallel walker + content matcher in `sc-core`, unit tests on a generated temp tree.
- Results in a virtual list: streaming, sortable, "go to file" (opens in active panel and focuses the item), "feed to panel" (results as a virtual folder in a tab).
- **Accept:**
  - Name search over a full system drive is in the same ballpark as `fd` (non-indexed search) [compare with `fd` on the same machine; Unsure until measured].
  - Cancel stops all workers within 100 ms.
  - Content search handles UTF-8 and UTF-16LE text and files locked by other processes (skipped, reported, no crash).
  - Results appear while searching, UI responsive throughout.

### M5 - Polish and power features (pick by need)
- F3 quick viewer (text/hex, memory-mapped), F4 open in external editor (configurable).
- Quick filter in panel (type to filter `view`).
- Folder size calculation (Space on folder) in background.
- Settings UI (fonts, colors, hotkeys, theme mode); the file itself exists since M0. Fonts and colors
  done 2026-12-21, hotkeys 2026-12-22, with a table of them under Help > Hotkeys. Design: `docs/superpowers/specs/2026-12-22-hotkeys-design.md`.
- Optional MFT/USN index via elevated helper (not done).

### Compare and synchronize (done 2026-12-08)
- Shift+F2 folder compare in the panels, Ctrl+Shift+F2 synchronization (no deletes),
  Ctrl+Shift+F3 file compare (text diff / hex). Design:
  `docs/superpowers/specs/2026-12-08-compare-design.md`.

### Multi-Rename (done 2026-12-22)
- Ctrl+M: new names by masks, find and replace, case and counter, seen before anything is renamed.
  On disk on a thread, swaps and rings included, never over an existing file, with Undo; in zip, 7z
  and tar as one rewrite of the archive, without Undo.
- Left out for now: SSH servers, regular expressions, saved templates, files from subfolders.
  Design: `docs/superpowers/specs/2026-12-22-multi-rename-design.md`.

### Archives as folders
- Step 1, done (2026-12-08): read-only browsing of zip, 7z, tar, tar.gz, tar.bz2 and tar.xz
  in the panel with pure Rust crates; open/view/edit from a temp copy, F5 extracts through the
  copy engine. Design: `docs/superpowers/specs/2026-12-08-archive-browse-design.md`.
- Step 2, done (2026-12-08): writing into zips by rewriting them (untouched entries copied
  raw, atomic swap with `ReplaceFileW`): F5/F6 into, out of and within a zip, F7, rename, F8,
  F4 save-back with an exit question, a reader/writer gate per archive.
  Design: `docs/superpowers/specs/2026-12-08-zip-write-design.md`.
- RAR, done (2026-12-08): RAR 1.3-7 with the pure Rust `rars` crate, volume sets, encrypted
  names and files with a password dialog. Design: `docs/superpowers/specs/2026-12-08-rar-design.md`.
- Passwords of zip and 7z, and packing (Alt+F5), done (2026-12-21).
- Writing into 7z, tar, tar.gz, tar.bz2 and tar.xz, done (2026-12-22): the same operations as in
  a zip. Whole 7z blocks and tar entries are copied raw, an encrypted 7z stays encrypted.
  Design: `docs/superpowers/specs/2026-12-22-archive-write-design.md`.

---

## 6. Measurement and quality gates

Run at the end of every milestone and record in `docs/metrics.md`:

| Metric | How |
|---|---|
| Release exe size | file size after `cargo build --release` |
| Cold start to first paint | `QueryPerformanceCounter` from `main` to first `WM_PAINT` of the list, logged in a debug-only build |
| 100k-entry folder: time to first rows / full load | test folder generated by a script, logged timestamps |
| Idle CPU / working set | Task Manager or `GetProcessMemoryInfo` |
| Search: full drive name search time | compare with `fd` on the same drive |

Quality:
- `cargo clippy -- -D warnings` and `cargo test` (core crates) must pass.
- Every `unsafe` block gets a one-line `// SAFETY:` comment.
- Smoke-test checklist per milestone run manually on both Windows 10 (22H2) and Windows 11.

---

## 7. Decisions log (all initial questions answered)

1. ~~Minimum Windows version~~ Decided 2026-12-07: support Windows 10 and 11 (see section 1.1).
2. ~~Copy engine~~ Done: own TC-style copy queue for F5/F6; F8/Del, rename and new folder still use `IFileOperation`.
3. ~~Hotkeys~~ Decided: Total Commander defaults, remappable (section 1.3); done 2026-12-22.
4. ~~Portable mode~~ Decided: yes, with `%APPDATA%` fallback (section 1.3).
5. ~~Dark theme~~ Decided: built in from M0 (section 1.2).
