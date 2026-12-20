# Updating the app from GitHub Releases — design

> **Superseded (2026-12-20).** The app no longer downloads or replaces its exe. It checks
> GitHub for releases once, a few seconds after start (at most once a day; not again while
> it runs) or from Help > Check for Updates, and shows the banner, whose button opens the
> release page in the browser; installing is done by hand. The download, checksum,
> unpacking, exe swap and restart described below were removed
> (`sc_core::update::{package, swap}` are gone). At start the app only deletes the
> `<stem>.old.exe` an earlier self-updating version left.

## Intent

Every merged PR becomes a GitHub Release (`.github/workflows/release.yml`), and Rust
Commander is a single portable exe the user runs from wherever they put it (the owner's
copy is `D:\RustCommander.exe`, a release build). Today getting a new version means
opening the release page, downloading the zip and swapping the exe by hand. The app should
notice a newer release by itself and, on one click, replace its own exe and come back with
the same tabs.

## Goals

- **Check:** a background check a few seconds after start, at most once a day, while
  "Check for updates at startup" is on (Settings dialog, on by default). Help > "Check for
  Updates..." checks at once and always answers, also with "You have the latest version"
  or the error.
- **Banner:** a newer release shows a full-width banner row above the command line:

  ```
   ⬆ Rust Commander v0.1.23 is available (you have v0.1.20)   [What's new]  [Update]  [×]
  ```

  - **What's new** opens a window with the release notes of every release newer than the
    running one, newest first (the notes CI writes: a list of PR titles).
  - **×** hides the banner until a release newer than the one shown appears.
  - A failed or offline startup check shows nothing; only the manual check reports errors.
- **Update:** clicking Update
  1. downloads the release zip in the background, progress in the banner
     ("Downloading v0.1.23… 45%", with Cancel);
  2. checks its SHA-256 against the release's `.zip.sha256` asset;
  3. takes `RustCommander.exe` out of the zip into the exe's folder under a temporary name
     and checks it is a PE whose file version equals the release tag;
  4. closes the app the normal way (the same checks as Alt+F4: unsaved edits, consoles,
     running copy jobs, shell operations; then settings and tabs are saved). If the user
     cancels there, the banner says "v0.1.23 is ready — installed when you exit
     [Restart now]" and nothing was replaced yet;
  5. renames the running exe to `RustCommander.old.exe`, renames the new one into its
     place, starts it and waits for it to come up; then the old process exits;
  6. the new version deletes `RustCommander.old.exe` (details under "Calls made").
  If anything in 5 fails, the exes are renamed back and the error is shown; the app keeps
  running.
- **Not writable:** when the exe's folder cannot be written (Program Files), Update says so
  and offers to open the release page in the browser. No elevation.

## Non-goals

- Elevation (UAC) to update an installed copy, an installer, MSI, winget.
- Silent or automatic installation without a click.
- Rolling back to an older version from the app (the `.old.exe` is deleted on the next
  start; older releases stay on GitHub).
- Verifying build provenance attestations or a signature. Trust is HTTPS to GitHub plus the
  SHA-256 file of the same release: it catches a broken download, not a replaced release.
  A signature can be added later as its own step.
- Pre-releases and drafts (skipped), channels, other repositories.

## Anti-goals

- Slowing the start or blocking the UI thread on the network: all HTTP runs on a worker.
- A modal window at start, or anything that nags on every start.
- Replacing the exe while the user still has unsaved edits, running copies or consoles
  they did not agree to close.
- Leaving the user without a working exe: every step before the final rename can fail
  without touching the running one, and the final swap undoes itself on failure.
- Sending anything about the user: requests carry only a generic `User-Agent:
  RustCommander/<version>`.

## Constraints

- Windows 10 1703+ / 11, x64, one static-CRT exe; dependencies are kept minimal and audited
  (`audit.yml`).
- The release asset names are fixed by CI: `RustCommander-vX.Y.Z-windows-x64.zip` (holding
  `RustCommander.exe`, `README.md`, `LICENSE`) and `RustCommander-vX.Y.Z-windows-x64.zip.sha256`
  (`<hex>  <zip name>`). Tags are `vX.Y.Z`.
- The repository is public: the GitHub REST API answers without a token (60 requests an
  hour per IP, plenty for one check a day).
- Windows lets a running exe be renamed, not deleted or overwritten.
- Releases are frequent (several a day): the banner shows only the newest, the notes
  window lists all skipped ones.
- Settings live in `RustCommander.ini` (`sc_core::settings`), next to the exe or in
  `%APPDATA%`; values read from it are not trusted.

## Approaches

1. **All in the app, on what it already has (picked).** HTTP through WinHTTP (part of
   Windows, reached through the `windows` crate already used), the `zip` crate already
   used to read the zip, `sha2` (already in `Cargo.lock`) for the hash, and one new
   dependency, `serde_json`, to parse the API's JSON rather than hand-parse network data.
   The swap is done by the app itself by renaming. Decision logic lives in `sc-core` with
   unit tests. Costs more of our own code; adds almost nothing to the exe or the
   dependency tree.
2. **The `self_update` crate.** Does GitHub releases, download and exe replacement out of
   the box, but brings an HTTP client with its own TLS stack (`reqwest`/`ureq` + `rustls`):
   dozens of crates and a larger exe, against the project's minimal-dependency habit; the
   banner, notes window and close checks would still be ours. Rejected.
3. **A separate updater exe** that waits for the app to exit and swaps the file. Standard
   for installers, not needed here since a running exe can be renamed; it would add a
   second binary to every release. Rejected.

PowerShell (`Invoke-WebRequest`) was dropped at once: fragile and disliked by antivirus.

## Decided

- Approach 1.
- Banner, not a dialog; the flow above.
- Check at start at most once a day, on by default, with a Settings checkbox and a manual
  Help menu item.
- HTTPS + SHA-256 of the same release; no signature for now.
- **No "downloaded from the internet" mark** (`Zone.Identifier`) on the new exe. The app
  checks the download itself (hash, file version), and the mark would only make SmartScreen
  warn about the unsigned exe on every start from Explorer after each of the frequent
  updates. (Unlike extraction from an archive, where the mark is carried over on purpose.)

## Calls made in this design (the user may still change them)

- **Development builds do not check by themselves.** Local builds report the version in
  `Cargo.toml` (0.1.0) and would always see an "update". The release workflow marks its
  builds (an environment variable read at compile time, e.g. `RC_RELEASE_BUILD=1` via
  `option_env!`); without the mark the startup check is off and the manual check works but
  says it is a development build before offering the newest release.
- **What is fetched:** `GET https://api.github.com/repos/StasEdward/RustCommander/releases?per_page=30`
  (newest first; enough for the notes of the skipped releases). Drafts and pre-releases
  are skipped. The repository is a constant in `sc-core`.
- **Hosts:** HTTPS only. Downloads are followed through GitHub's redirect to
  `*.githubusercontent.com`; a redirect to anything else, or from HTTPS to HTTP, fails.
- **Limits:** API answer at most 2 MiB, zip at most 64 MiB, the exe inside at most
  64 MiB; larger is an error. Timeouts: 15 s to connect, 60 s without data.
- **Version order:** numeric `X.Y.Z`; anything that does not parse is ignored.
- **Settings keys:** `[Update] CheckAtStartup=1`, `LastCheck=<unix seconds>`,
  `Dismissed=vX.Y.Z` (the release the user closed the banner for). A `LastCheck` in the
  future is treated as never.
- **Where the files go:** the download goes to `%TEMP%`; the new exe is written next to the
  running one (same volume, so the final step is two renames; naming under "Several running
  copies" below).
- **Restart and confirmation:** the new exe is started with no arguments; it restores tabs
  from the settings the old one just saved. The old process does not exit as soon as
  `CreateProcess` succeeds: it waits (up to 20 s, `WaitForInputIdle` plus "has not exited")
  for the new one to come up. If it does not, the old process ends the new one if still
  running, renames the exes back, stays open and reports the error. Only then does the old
  window close.
- **Deleting the old exe:** the new version tries to delete `RustCommander.old.exe` at
  start and again about 30 s later (by then the old process has exited); a failure is
  quiet and retried at the next start.
- **Re-check while running:** a copy left open checks again every 24 h, by the same rule as
  at start. A banner closed with × comes back only for a release newer than the dismissed
  one.
- **A downloaded update that was not installed** (the user cancelled the close questions,
  banner "ready — installed when you exit [Restart now]"): on the next normal exit the swap
  is done without starting the new exe, so the next start runs the new version. On a
  Windows shutdown (`WM_ENDSESSION`) likewise, renames only. If the swap fails at exit, the
  new exe is left and dropped at the next start.
- **Several running copies:** the new exe is written as `RustCommander.new-<pid>.exe`;
  start-up cleanup removes only `.new-<pid>.exe` files whose process is no longer running,
  so one copy never deletes another copy's pending update.
- **The exe name** is whatever the running exe is called (`std::env::current_exe`), not
  always `RustCommander.exe`.

## Left to the builder

- Module split (e.g. `sc_core::update` for parsing, version order, asset choice, notes,
  "is a check due"; `sc_app::update` for WinHTTP, worker thread, banner, notes window).
- How the banner is painted and hit-tested (like the bottom button row), its colours in
  both themes, keyboard access, DPI.
- The notes window (a simple read-only dialog or the viewer's Markdown rendering).
- Progress reporting and cancellation between the worker and the window.
- Exact texts of errors and dialogs.
- Tests: unit tests for everything in `sc-core` (JSON samples of real API answers, version
  order, asset choice, `.sha256` parsing, due-check, settings round trip); the swap tested
  on temporary files.
