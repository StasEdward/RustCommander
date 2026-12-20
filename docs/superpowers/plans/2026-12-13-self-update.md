# Self-update from GitHub Releases Implementation Plan

> **Superseded (2026-12-20).** The app no longer downloads or replaces its exe. It checks
> GitHub for releases once, a few seconds after start (at most once a day; not again while
> it runs) or from Help > Check for Updates, and shows the banner, whose button opens the
> release page in the browser; installing is done by hand. The download, checksum,
> unpacking, exe swap and restart tasks below describe code that was removed
> (`sc_core::update::{package, swap}` are gone). At start the app only deletes the
> `<stem>.old.exe` an earlier self-updating version left.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Rust Commander notices a newer GitHub Release, shows a banner, and on one click
replaces its own exe and restarts with the same tabs.

**Architecture:** Everything that can be decided without Windows lives in a new
`sc_core::update` module (release JSON, version order, due-check, notes, SHA-256, zip
extraction, the rename swap) with unit tests. `sc_app::update` holds the WinHTTP client,
the worker thread, the banner, the menu item and the restart/exit hooks in `window.rs`.

**Tech Stack:** Rust 2024, `windows` 0.101 (WinHTTP, version info), `zip` 9 and `sha2`
0.11 (both already in `Cargo.lock`), new: `serde_json` 1.

**Spec:** `docs/superpowers/specs/2026-12-13-self-update-design.md`

## Global Constraints

- Repository constant: `StasEdward/RustCommander`. API URL:
  `https://api.github.com/repos/StasEdward/RustCommander/releases?per_page=30`.
- Asset names: `RustCommander-vX.Y.Z-windows-x64.zip` and `…zip.sha256` (`<hex>  <zip name>`);
  the exe inside the zip is `RustCommander.exe`. Tags `vX.Y.Z`; drafts and pre-releases skipped.
- HTTPS only; redirects allowed only to `github.com`, `api.github.com` or a host ending in
  `.githubusercontent.com`; never HTTPS→HTTP.
- Limits: API answer ≤ 2 MiB, zip ≤ 64 MiB, exe inside ≤ 64 MiB. Timeouts: 15 s connect,
  60 s without data.
- `User-Agent: RustCommander/<version>`; nothing else about the user is sent.
- Startup check: a few seconds after start (5 s), at most once per 24 h, only when
  `CheckAtStartup` is on **and** the exe is a release build. Re-check every 24 h while running.
- INI: `[Update] CheckAtStartup=1`, `LastCheck=<unix seconds>`, `Dismissed=vX.Y.Z`; a
  `LastCheck` in the future counts as never.
- Restart wait: up to 20 s (`WaitForInputIdle` + "has not exited"), then roll back.
- `.old.exe` deleted at start and ~30 s later; pending new exe named `<stem>.new-<pid>.exe`;
  cleanup removes only those whose pid is not running.
- No `Zone.Identifier` on the new exe. No elevation. No network on the UI thread.
- New dependency allowed: `serde_json` only. Clippy `-D warnings`, rustfmt, every `unsafe`
  block with a `// SAFETY:` comment (workspace lint).

## Review Focus

1. **Exe folder not writable** (Program Files, read-only share): Update must say so and offer
   the release page, never leave a half-written file. → Task 4 test
   `swap_reports_not_writable`.
2. **GitHub answers something else** (403 rate limit, HTML error page, truncated JSON): the
   startup check stays silent, the manual check shows the error, no banner. → Task 1 test
   `garbage_and_error_answers_are_errors`; Task 6 maps non-200 to an error text.
3. **The exe was renamed** (`RC.exe`, `rc-dev.exe`): every derived name comes from the
   running exe's stem, and the new exe takes the running exe's name. → Task 4 test
   `names_follow_the_running_exe`.
4. **Download cut off or cancelled midway / disk full**: no `.new-<pid>.exe` and no temp zip
   remain, the running exe is untouched. → Task 3 test
   `a_failed_extraction_leaves_nothing`.
5. **A release without its `.sha256`, or a hash file naming another zip**: the release is not
   offered / the update fails before anything is written next to the exe. → Task 1 test
   `a_release_without_its_hash_file_is_skipped`; Task 3 test `hash_file_for_another_zip_is_rejected`.

---

### Task 1: Releases, versions and notes (`sc_core::update`)

**Files:**
- Create: `crates/sc-core/src/update/mod.rs`, `crates/sc-core/src/update/release.rs`
- Create: `crates/sc-core/tests/data/update/releases.json` (a trimmed real answer from
  `gh api repos/StasEdward/RustCommander/releases`: v0.1.20 and v0.1.19 as they are, plus
  hand-made entries: a draft `v0.1.24`, a pre-release `v0.1.23`, a tag `nightly`, and
  `v0.1.21` with its zip but no `.sha256` asset)
- Modify: `crates/sc-core/src/lib.rs` (`pub mod update;`), `crates/sc-core/Cargo.toml`
  (`serde_json = "1"`)

**Interfaces:**
- Produces:
  - `pub const REPO: &str = "StasEdward/RustCommander";`
  - `pub fn releases_url() -> String`
  - `#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)] pub struct Version { pub major: u32, pub minor: u32, pub patch: u32 }`
    with `Version::parse(s: &str) -> Option<Version>` (accepts `0.1.20` and `v0.1.20`,
    nothing else), `impl Display` → `0.1.20`, `Version::tag(&self) -> String` → `v0.1.20`.
  - `#[derive(Clone, Debug, PartialEq, Eq)] pub struct Release { pub version: Version, pub notes: String, pub html_url: String, pub zip_name: String, pub zip_url: String, pub zip_size: u64, pub sha_url: String }`
  - `pub fn parse_releases(json: &str) -> Result<Vec<Release>, String>` — newest first.
  - `pub fn newer_than(releases: &[Release], current: Version) -> Vec<&Release>` — newest first.
  - `pub fn notes_markdown(newer: &[&Release], current: Version) -> String`
  - `pub fn allowed_url(url: &str) -> bool`

- [ ] **Step 1: Write the failing tests** in `release.rs` (`#[cfg(test)] mod tests`)

```rust
#[test]
fn versions_parse_and_order() {
    assert_eq!(Version::parse("v0.1.20"), Some(Version { major: 0, minor: 1, patch: 20 }));
    assert_eq!(Version::parse("0.1.20"), Version::parse("v0.1.20"));
    for bad in ["", "v1.2", "1.2.3.4", "v1.2.x", "V1.2.3", " 1.2.3", "1.2.3-rc1"] {
        assert_eq!(Version::parse(bad), None, "{bad}");
    }
    assert!(Version::parse("0.1.10") > Version::parse("0.1.9"));
    assert!(Version::parse("0.2.0") > Version::parse("0.1.99"));
    assert_eq!(Version::parse("v0.1.9").unwrap().tag(), "v0.1.9");
}

#[test]
fn releases_parse_newest_first_skipping_unusable() {
    let r = parse_releases(include_str!("../../tests/data/update/releases.json")).unwrap();
    let tags: Vec<String> = r.iter().map(|r| r.version.tag()).collect();
    assert_eq!(tags, ["v0.1.20", "v0.1.19"]); // draft, pre-release, bad tag, no-hash gone
    assert_eq!(r[0].zip_name, "RustCommander-v0.1.20-windows-x64.zip");
    assert!(r[0].zip_url.ends_with("/v0.1.20/RustCommander-v0.1.20-windows-x64.zip"));
    assert!(r[0].sha_url.ends_with(".zip.sha256"));
    assert!(r[0].notes.contains("Separate hidden/system"));
}

#[test]
fn a_release_without_its_hash_file_is_skipped() {
    // In the fixture, v0.1.21 has its zip but no .zip.sha256 asset.
    let r = parse_releases(include_str!("../../tests/data/update/releases.json")).unwrap();
    assert!(r.iter().all(|r| r.version != Version::parse("0.1.21").unwrap()));
}

#[test]
fn garbage_and_error_answers_are_errors() {
    for s in ["", "<html>rate limited</html>", "{\"message\":\"API rate limit exceeded\"}", "[{\"tag_name\":"] {
        assert!(parse_releases(s).is_err(), "{s}");
    }
    assert_eq!(parse_releases("[]").unwrap(), vec![]);
}

#[test]
fn newer_releases_and_their_notes() {
    let r = parse_releases(include_str!("../../tests/data/update/releases.json")).unwrap();
    let cur = Version::parse("0.1.18").unwrap();
    let newer = newer_than(&r, cur);
    assert_eq!(newer.len(), 2);
    let md = notes_markdown(&newer, cur);
    assert!(md.find("## v0.1.20").unwrap() < md.find("## v0.1.19").unwrap());
    assert!(newer_than(&r, Version::parse("0.1.20").unwrap()).is_empty());
}

#[test]
fn only_github_https_urls_are_allowed() {
    assert!(allowed_url("https://api.github.com/repos/x/y/releases"));
    assert!(allowed_url("https://github.com/x/y/releases/download/v1.0.0/a.zip"));
    assert!(allowed_url("https://release-assets.githubusercontent.com/a?b=c"));
    for bad in ["http://github.com/x", "https://github.com.evil.io/x", "https://evilgithubusercontent.com/x",
                "https://user@github.com/x", "https://example.com/x", "ftp://github.com/x"] {
        assert!(!allowed_url(bad), "{bad}");
    }
}
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p sc-core update::`
Expected: compile errors (module missing).

- [ ] **Step 3: Implement** in `release.rs`, re-exported from `update/mod.rs`.

Parse with `serde_json::Value` (no derive): the root must be an array; for each object
read `tag_name`, `draft`, `prerelease`, `body` (missing → empty), `html_url`, `assets[]`
(`name`, `browser_download_url`, `size`). The zip asset is the one named exactly
`RustCommander-{tag}-windows-x64.zip`, the hash asset `{zip}.sha256`; a release missing
either is skipped. Reject input over 2 MiB with an error before parsing. `notes_markdown`:
a heading `# What's new since v{current}` then per release `## v{X.Y.Z}` and its body.
`allowed_url`: scheme `https://`, no `@` in the authority, host (lowercased, up to `/`, `?`,
`:`) equal to `github.com` / `api.github.com` or ending in `.githubusercontent.com`.

- [ ] **Step 4: Run the tests**

Run: `cargo test -p sc-core update::`
Expected: PASS.

- [ ] **Step 5: Commit** — `feat(update): parse GitHub releases and versions`

---

### Task 2: Update settings and when to check

**Files:**
- Create: `crates/sc-core/src/update/schedule.rs`
- Modify: `crates/sc-core/src/settings.rs` (new field, read/write, tests)

**Interfaces:**
- Consumes: `Version` (Task 1).
- Produces:
  - `#[derive(Debug, Clone, PartialEq, Eq)] pub struct UpdateSettings { pub check_at_startup: bool, pub last_check: Option<u64>, pub dismissed: Option<Version> }`,
    `Default` = `{ true, None, None }`; field `Settings::update: UpdateSettings`.
  - `pub const CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;`
  - `pub fn check_due(last_check: Option<u64>, now: u64) -> bool`
  - `pub fn banner_for(newest: Option<Version>, current: Version, dismissed: Option<Version>) -> Option<Version>`

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn a_check_is_due_once_a_day() {
    let day = CHECK_INTERVAL_SECS;
    assert!(check_due(None, 1_000));
    assert!(!check_due(Some(1_000), 1_000 + day - 1));
    assert!(check_due(Some(1_000), 1_000 + day));
    assert!(check_due(Some(5_000), 1_000), "a LastCheck in the future counts as never");
}

#[test]
fn the_banner_skips_a_dismissed_release_only() {
    let v = |s| Version::parse(s);
    assert_eq!(banner_for(v("0.1.23"), v("0.1.20").unwrap(), None), v("0.1.23"));
    assert_eq!(banner_for(v("0.1.23"), v("0.1.20").unwrap(), v("0.1.23")), None);
    assert_eq!(banner_for(v("0.1.24"), v("0.1.20").unwrap(), v("0.1.23")), v("0.1.24"));
    assert_eq!(banner_for(v("0.1.20"), v("0.1.20").unwrap(), None), None);
    assert_eq!(banner_for(None, v("0.1.20").unwrap(), None), None);
}

// settings.rs
#[test]
fn update_settings_roundtrip_and_bad_values() {
    let s = Settings { update: UpdateSettings { check_at_startup: false, last_check: Some(42),
        dismissed: Version::parse("0.1.23") }, ..Settings::default() };
    let mut ini = Ini::default();
    s.write_to(&mut ini);
    assert_eq!(Settings::from_ini(&ini).update, s.update);
    let ini = Ini::parse("[Update]\nCheckAtStartup=x\nLastCheck=-5\nDismissed=latest\n");
    assert_eq!(Settings::from_ini(&ini).update, UpdateSettings::default());
}
```

- [ ] **Step 2: Run to see them fail** — `cargo test -p sc-core schedule:: update_settings` → compile errors.
- [ ] **Step 3: Implement** `schedule.rs` and the `[Update]` section in `settings.rs`
  (constants `SEC_UPDATE`, keys `CheckAtStartup`, `LastCheck`, `Dismissed`; `Dismissed` written
  as the tag, empty when none).
- [ ] **Step 4: Run** `cargo test -p sc-core` → PASS (existing settings tests still green).
- [ ] **Step 5: Commit** — `feat(update): settings and check schedule`

---

### Task 3: Checking and unpacking a download

**Files:**
- Create: `crates/sc-core/src/update/package.rs`
- Modify: `crates/sc-core/Cargo.toml` (`sha2 = "0.11"`, the version already locked)

**Interfaces:**
- Produces:
  - `pub fn parse_sha256_file(text: &str, zip_name: &str) -> Result<[u8; 32], String>`
  - `pub fn sha256_file(path: &Path) -> io::Result<[u8; 32]>`
  - `pub const MAX_EXE: u64 = 64 << 20;` `pub const MAX_ZIP: u64 = 64 << 20;`
  - `pub fn extract_exe(zip: &Path, dest: &Path) -> Result<(), String>` — writes the zip's
    `RustCommander.exe` to `dest`; on any failure `dest` does not exist afterwards.

- [ ] **Step 1: Write the failing tests** (build zips in a temp dir with `zip::ZipWriter`)

```rust
#[test]
fn hash_file_is_read_for_its_zip() {
    let hex = "bae99030e90ca4c138b56f9267f5db1f294a5737cb15467fe5538755ecef72a4";
    let h = parse_sha256_file(&format!("{hex}  A.zip\r\n"), "A.zip").unwrap();
    assert_eq!(h[0], 0xba);
    assert!(parse_sha256_file(&format!("{}  A.zip", &hex[..60]), "A.zip").is_err());
    assert!(parse_sha256_file("", "A.zip").is_err());
}

#[test]
fn hash_file_for_another_zip_is_rejected() {
    let hex = "00".repeat(32);
    assert!(parse_sha256_file(&format!("{hex}  B.zip"), "A.zip").is_err());
}

#[test]
fn the_exe_is_taken_out_of_the_zip() { /* zip with README.md + RustCommander.exe (b"MZ..."):
   extract_exe → dest holds exactly the exe bytes */ }

#[test]
fn a_failed_extraction_leaves_nothing() {
    // (a) zip without RustCommander.exe, (b) a file that is not a zip, (c) the exe entry
    // declaring a size over MAX_EXE: each is Err and `dest` does not exist.
}
```

- [ ] **Step 2: Run to see them fail** — `cargo test -p sc-core package::` → compile errors.
- [ ] **Step 3: Implement.** `extract_exe` writes to `dest` with `.part` appended, checks the
  entry's declared size and stops reading past `MAX_EXE`, then renames to `dest`; on error
  removes the `.part`. Only the entry named exactly `RustCommander.exe` at the zip root counts.
- [ ] **Step 4: Run** `cargo test -p sc-core package::` → PASS.
- [ ] **Step 5: Commit** — `feat(update): verify and unpack a release zip`

---

### Task 4: Swapping the exe and cleaning up

**Files:**
- Create: `crates/sc-core/src/update/swap.rs`

**Interfaces:**
- Produces:
  - `pub fn pending_path(exe: &Path, pid: u32) -> PathBuf` → `<dir>\<stem>.new-<pid>.exe`
  - `pub fn old_path(exe: &Path) -> PathBuf` → `<dir>\<stem>.old.exe`
  - `pub enum SwapError { NotWritable(io::Error), Other(io::Error) }` (+ `Display`)
  - `pub struct Swapped { exe: PathBuf, old: PathBuf }` with `pub fn undo(self) -> io::Result<()>`
  - `pub fn swap_in(exe: &Path, new: &Path) -> Result<Swapped, SwapError>` — `exe`→`old`,
    `new`→`exe`; if the second rename fails, the first is undone before returning.
  - `pub fn can_write_dir(dir: &Path) -> bool` (creates and removes a probe file)
  - `pub fn cleanup(exe: &Path, is_running: impl Fn(u32) -> bool)` — deletes `old_path(exe)`
    and every `<stem>.new-<pid>.exe` whose pid is not running; errors ignored.

- [ ] **Step 1: Write the failing tests** (temp dir; on Windows, a read-only dir is not
  enough to block renames, so simulate "not writable" with a dir that does not exist or a
  file held open without `FILE_SHARE_DELETE` via `std::os::windows::fs::OpenOptionsExt`)

```rust
#[test]
fn names_follow_the_running_exe() {
    let exe = Path::new(r"D:\tools\rc-dev.exe");
    assert_eq!(pending_path(exe, 77), Path::new(r"D:\tools\rc-dev.new-77.exe"));
    assert_eq!(old_path(exe), Path::new(r"D:\tools\rc-dev.old.exe"));
}

#[test]
fn swap_and_undo() { /* exe="old", new="new": after swap_in exe reads "new", old_path reads
   "old", pending file gone; undo() restores exe="old" and no .old.exe */ }

#[test]
fn a_failed_second_rename_puts_the_exe_back() { /* `new` path does not exist → Err, exe still
   reads "old", no .old.exe */ }

#[test]
fn swap_reports_not_writable() { /* exe held open without FILE_SHARE_DELETE → first rename
   fails → Err(SwapError::NotWritable(_)) for ERROR_ACCESS_DENIED / sharing violation, and
   nothing changed */ }

#[test]
fn cleanup_spares_other_running_copies() {
    // files: rc.old.exe, rc.new-1.exe, rc.new-2.exe, other.new-1.exe
    cleanup(&dir.join("rc.exe"), |pid| pid == 2);
    // left: rc.new-2.exe, other.new-1.exe
}
```

- [ ] **Step 2: Run to see them fail** — `cargo test -p sc-core swap::` → compile errors.
- [ ] **Step 3: Implement** with `std::fs::rename`. `NotWritable` = `PermissionDenied` or raw
  OS error 5 / 32 on the first rename. Pid parsing in `cleanup` accepts digits only.
- [ ] **Step 4: Run** `cargo test -p sc-core swap::` → PASS.
- [ ] **Step 5: Commit** — `feat(update): swap the exe by renaming, with undo and cleanup`

---

### Task 5: HTTPS client and release-build marker (`sc_app::update::http`)

**Files:**
- Create: `crates/sc-app/src/update/mod.rs`, `crates/sc-app/src/update/http.rs`
- Modify: `crates/sc-app/Cargo.toml` (features `Win32_Networking_WinHttp`),
  `crates/sc-app/src/main.rs` (`mod update;`), `.github/workflows/release.yml` (step
  "Build release": `env: RC_RELEASE_BUILD: "1"`)

**Interfaces:**
- Consumes: `sc_core::update::{allowed_url, MAX_ZIP}`.
- Produces:
  - `pub fn is_release_build() -> bool` → `option_env!("RC_RELEASE_BUILD") == Some("1")`
  - `pub fn current_version() -> Version` (from `CARGO_PKG_VERSION`)
  - `#[derive(Clone, Default, Debug)] pub struct Cancel(Arc<AtomicBool>)` (`cancel()`, `is_cancelled()`)
  - `pub fn get(url: &str, max: u64, cancel: &Cancel) -> Result<Vec<u8>, String>`
  - `pub fn download(url: &str, to: &Path, max: u64, cancel: &Cancel, progress: &mut dyn FnMut(u64, Option<u64>)) -> Result<(), String>`
    — on error or cancel `to` does not exist.

- [ ] **Step 1: Write the tests**

```rust
#[test]
fn a_dev_build_is_not_a_release_build() { assert!(!is_release_build()); } // tests are never stamped

#[test]
fn urls_outside_github_are_refused_before_connecting() {
    let e = get("https://example.com/", 10, &Cancel::default()).unwrap_err();
    assert!(e.contains("not allowed"), "{e}");
}

#[test]
#[ignore = "network"]
fn the_real_api_answers() {
    let body = get(&sc_core::update::releases_url(), 2 << 20, &Cancel::default()).unwrap();
    assert!(!sc_core::update::parse_releases(std::str::from_utf8(&body).unwrap()).unwrap().is_empty());
}
```

- [ ] **Step 2: Run** `cargo test -p sc-app update::http` → compile errors.
- [ ] **Step 3: Implement** with WinHTTP on the calling (worker) thread: `WinHttpOpen`
  (user agent per Global Constraints, `WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY`), timeouts
  15 s / 60 s, `WINHTTP_FLAG_SECURE`, redirects disabled (`WINHTTP_DISABLE_REDIRECTS`) and
  followed by hand up to 5 times, each `Location` checked with `allowed_url`. Status ≠ 200
  → `Err("GitHub answered <status>")`. Read in chunks, stop over `max`, check `cancel`
  between chunks. `download` writes `<to>.part` then renames. Handles closed by a small
  RAII wrapper.
- [ ] **Step 4: Run** `cargo test -p sc-app update::http` → PASS; once by hand:
  `cargo test -p sc-app update::http -- --ignored` → PASS.
- [ ] **Step 5: Commit** — `feat(update): HTTPS client on WinHTTP; mark release builds`

---

### Task 6: Checking, the banner and "What's new"

**Files:**
- Create: `crates/sc-app/src/update/banner.rs`, `crates/sc-app/src/update/worker.rs`
- Modify: `crates/sc-app/src/window.rs`, `crates/sc-app/src/menu.rs`,
  `crates/sc-app/src/dialog.rs` (Settings checkbox), `README.md` (a short "Updates" section)

**Interfaces:**
- Consumes: Tasks 1, 2, 5.
- Produces:
  - `pub const WM_APP_UPDATE: u32 = WM_APP + 15;` (worker → window; payload via `mpsc`)
  - `pub enum Event { Checked { manual: bool, result: Result<Vec<Release>, String> }, Progress { done: u64, total: Option<u64> }, Ready(Result<PathBuf, String>) }`
  - `pub fn spawn_check(hwnd: HWND, manual: bool, tx: Sender<Event>)`
  - `pub enum State { Idle, Available(Release), Downloading { release: Release, done: u64, total: Option<u64>, cancel: Cancel }, Ready { release: Release, new_exe: PathBuf }, Failed { release: Release, error: String } }`
  - Banner: `pub const BANNER_HEIGHT: i32` (96-DPI px, same as `cmdbar::CMD_ROW_HEIGHT`),
    `pub fn paint(hdc, rect, theme, state, hot: Option<Part>)`, `pub fn hit(rect, state, pt, dpi) -> Option<Part>`,
    `pub enum Part { WhatsNew, Update, Dismiss, Cancel, RestartNow, OpenPage }`
  - `Cmd::CheckUpdates` appended last in `menu::Cmd`/`ALL`, Help menu item
    `"Check for &Updates..."` above About, button-bar name `cm_CheckForUpdates`.
  - `SettingsValues::check_updates: bool`, checkbox label `"Check for updates at startup"`.

- [ ] **Step 1: Write the failing tests** (pure parts only)

```rust
// banner.rs
#[test]
fn banner_texts() {
    // Available → "Rust Commander v0.1.23 is available (you have v0.1.20)" and parts
    //   [WhatsNew, Update, Dismiss]; Downloading{45%} → "Downloading v0.1.23… 45%" and [Cancel];
    // Ready → "v0.1.23 is ready — installed when you exit" and [RestartNow];
    // Failed → the error text and [OpenPage, Dismiss]; Idle → no banner (height 0).
}
// menu.rs: existing tests (`ids_roundtrip_and_unique`, `bar_commands_by_name`,
// `every_command_is_in_a_menu`) cover the new command once it is added.
```

- [ ] **Step 2: Run** `cargo test -p sc-app banner` → compile errors.
- [ ] **Step 3: Implement.**
  - `window.rs` layout: when the state is not `Idle`, a full-width `banner_row` of
    `scale(BANNER_HEIGHT)` between the panels' bottom and `cmd_row`; painted in `paint()` next
    to the command row, hit-tested first in `on_mouse_down`, hot state in `on_mouse_hover`.
  - Start: `SetTimer(TIMER_UPDATE_CHECK = 0x5C04, 5_000)`; on fire, if release build &&
    `check_at_startup` && `check_due(last_check, now)` → `spawn_check(manual=false)`; then
    re-arm for 24 h. `Cmd::CheckUpdates` → `spawn_check(manual=true)` regardless of build kind.
  - `Checked`: store `last_check = now` (only when the check succeeded) and save settings;
    pick `banner_for(newest, current, dismissed)` → `State::Available`. An automatic check
    that failed changes nothing and shows nothing (retried at the next due time). A manual
    check ignores `dismissed` (it always shows the newest). Manual: a message box
    for "latest" / error; for a development build, first line "This is a development build
    (v{current})." before offering the newest release.
  - What's new: write `notes_markdown` to `%TEMP%\RustCommander-whats-new.md` and open it
    with `viewer::open`.
  - Dismiss: `update.dismissed = Some(version)`, save, `State::Idle`.
  - Settings dialog: fourth panel checkbox after the special-folder icons one, added to
    `CHECKS`; dialog height grows by one row.
- [ ] **Step 4: Run** `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings` → PASS.
  By hand with a release-stamped build of an older version (`$env:RC_RELEASE_BUILD=1`,
  `Cargo.toml` version `0.1.1` locally, not committed): banner appears ~5 s after start,
  What's new lists the newer releases, × hides it and it stays hidden after restart.
- [ ] **Step 5: Commit** — `feat(update): check for updates, banner and what's new`

---

### Task 7: Download, install and restart

**Files:**
- Modify: `crates/sc-app/src/update/worker.rs`, `crates/sc-app/src/update/mod.rs`,
  `crates/sc-app/src/window.rs`

**Interfaces:**
- Consumes: Tasks 3, 4, 5, 6.
- Produces:
  - `pub fn spawn_download(hwnd: HWND, release: Release, exe: PathBuf, cancel: Cancel, tx: Sender<Event>)`
    — zip to `%TEMP%\<zip name>`, `parse_sha256_file` + `sha256_file` compare,
    `extract_exe(zip, pending_path(exe, pid))`, `file_version(&new) == release.version`,
    temp zip removed in every case; sends `Ready`.
  - `pub fn file_version(path: &Path) -> Option<Version>` (`GetFileVersionInfoW` /
    `VerQueryValueW` on `\`, `VS_FIXEDFILEINFO` major/minor/build).
  - `pub fn start_and_confirm(exe: &Path) -> Result<(), String>` — `CreateProcessW` with no
    arguments, then `WaitForInputIdle(…, 20_000)` and "still running"; on failure terminates
    the child and returns `Err`.
  - `MainWindow` fields: `update_state: RefCell<State>`, `restart_after_close: Cell<bool>`.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn file_versions_are_read() {
    let windir = std::env::var("SystemRoot").unwrap();
    let v = file_version(&Path::new(&windir).join(r"System32\notepad.exe")).unwrap();
    assert!(v.major >= 10, "{v}");
    assert_eq!(file_version(Path::new(r"C:\no\such.exe")), None);
}
```

- [ ] **Step 2: Run** `cargo test -p sc-app update::` → compile errors.
- [ ] **Step 3: Implement.**
  - Update click: `can_write_dir(exe dir)` false → banner `Failed` with "The folder of
    Rust Commander cannot be written." and `OpenPage` (opens `release.html_url` via the
    existing `shell_open`-style worker). Else `State::Downloading` + `spawn_download`.
    Cancel → `cancel.cancel()`, worker removes partial files, `State::Available`.
  - `Ready(Ok(new_exe))` → `State::Ready`, then `restart_after_close = true` and post
    `WM_CLOSE`.
  - `WM_CLOSE`, after the existing checks and `save_settings`: if `State::Ready`:
    `swap_in(exe, new_exe)`; if `restart_after_close`: `start_and_confirm(exe)`; on its
    failure `swapped.undo()`, set `State::Failed`, `restart_after_close = false`, message
    box, and **return without destroying the window**. If the user cancelled a check, set
    `restart_after_close = false` (the banner stays `Ready`, "installed when you exit").
  - `WM_ENDSESSION` (`wparam != 0`): if `State::Ready`, `swap_in` only, errors ignored.
  - Start (in `window::run`, before creating the window): `cleanup(exe, pid_is_running)`
    (`OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` + `GetExitCodeProcess == STILL_ACTIVE`),
    and a one-shot `TIMER_UPDATE_CLEANUP = 0x5C05` at 30 s that deletes `old_path(exe)` again.
- [ ] **Step 4: Run** `cargo test --workspace`, clippy, fmt → PASS. By hand (copy in a scratch
  folder, stamped as an older release build): Update → progress → app restarts on the newest
  release with the same tabs; `.old.exe` gone within ~30 s. Again with a copy job running and
  "No" at the close question → banner "ready — installed when you exit"; normal exit; next
  start is the new version. A copy in a folder without write access → `Failed` + Open page.
- [ ] **Step 5: Commit** — `feat(update): download, swap and restart`

---

## Done when

- All tasks committed on `feature/self-update`; `cargo fmt --check`, clippy `-D warnings`,
  `cargo test --workspace` pass; the by-hand checks of Tasks 6 and 7 done on a release-stamped
  build; README "Updates" section describes the banner, the setting and the manual check.
