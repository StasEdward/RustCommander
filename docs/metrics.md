# Metrics

Recorded at the end of each milestone (see PLAN.md section 6).

| Milestone | Date | Release exe size | Notes |
|---|---|---|---|
| M0 | 2026-12-07 | 258,048 bytes | Rust 1.100.1, windows 0.101, opt-level=3, fat LTO, static CRT (no vcruntime140 / api-ms-win-crt imports). Working set after start: ~13 MB. |
| M0 (dynamic CRT, reference) | 2026-12-07 | 161,280 bytes | Same build without `+crt-static`. Static CRT costs ~95 KB. |
| M1 | 2026-12-07 | 399,360 bytes | Static CRT. Two virtual ListViews, async listing, system icons. Working set after start (two panels, C:\ and user profile): ~25 MB; idle CPU over 5 s: 0 ms; 9 threads. |
| M2 | 2026-12-07 | 457,216 bytes | IFileOperation, context menu, watcher, input dialog. Smoke test (scripts/smoke_m2.ps1): working set ~40 MB after a copy and mkdir (shell COM DLLs loaded), idle CPU over 5 s: 0 ms, 11 threads. |

## M1 listing benchmark

`cargo run --release -p sc-core --example list_bench -- --create 100000` on the dev PC (SSD, %TEMP%, 100,000 empty files named `file_NNNNNN.txt`):

| Run | First batch (1,000 entries) | Full listing | UI-side sort total |
|---|---|---|---|
| 1 | 19.8 ms | 47.7 ms | 1.6 ms |
| 2 | 18.0 ms | 43.7 ms | 3.6 ms |
| 3 | 27.2 ms | 53.8 ms | 3.1 ms |

Caveats: warm cache; names were created already in sorted order, so sorting is near best case (random names will sort slower). Time to first painted rows in the real window is not measured yet.

## M3 (tabs), 2026-12-07
- Release exe: 487,424 bytes (static CRT), +30 KB over M2.
- smoke_m3.ps1, 3 left tabs + 1 right tab restored from the INI: working set 26.9 MB, 13 threads, idle CPU 0 ms over 5 s.
- 60 rapid tab switches: no crash, final listing correct.

## M4 (search), 2026-12-07
- Release exe: 613,376 bytes (+126 KB over M3; new: sc-core search/content/mask, memchr, search window).
- Name search `*.dll` over all of C:\ (288,508 folders, 1,710,053 files, 335,238 hits), 32 logical CPUs, warm cache:

| Threads | Time |
|---|---|
| 1 | 19.0 s |
| 4 | 11.2 s |
| 8 (default cap) | 10.8 s |
| 16 | 9.8 s |
| 32 | 8.8 s |

  Cold cache, 8 threads: 16.9 s. `dir C:\*.dll /s /b /a-d` (single thread): 41.1 s. First hit after ~32 ms.
  (Superseded below: the flat scaling was our walker, not the OS.)
- Cancel: Done arrives 0.3-5 ms after cancel (search_bench); 63 ms in the UI smoke test including 50 ms status polling.
- smoke_m4.ps1: content search finds UTF-8 and UTF-16LE text case-insensitively, reports a file locked with share mode 0 as "not readable" and goes on; idle CPU 0 ms, working set 30.7 MB after a cancelled C:\ search holding 157k results.

## Search vs fd, walker fix (2026-12-07)
- fd 10.5.2 (official release, SHA-256 matches GitHub's digest) in `target\tools\fd`, run as `fd -u -g *.dll C:\`.
- Before the fix: fd 4.5-4.9 s vs ours 10.7 s (8 threads). Single-threaded we were faster (18.9 s vs fd 21.8 s), so the problem was scaling.
- Cause (walk_exp.rs): one shared LIFO stack made all workers list sibling folders at the same time; FIFO was worse (12.4 s). Private per-thread stacks that hand the oldest subtrees to idle workers: 5.1 s.
- After the fix, same drive, warm cache:

| | 8 threads | 32 threads |
|---|---|---|
| fd | 4.84 s | 4.52 s |
| Rust Commander | 4.96 s | 4.48 s |

  Both find 337,086 matches (we now also walk OneDrive/cloud reparse folders; only links and junctions are skipped). Cancel: Done 0.8-4.7 ms after cancel in search_bench; 63-187 ms end-to-end in the UI smoke test (external script polling the status every 50 ms).

## M5 (polish), 2026-12-07
- Release exe: 669,696 bytes (+56 KB over M4: viewer, folder sizes, quick filter, settings dialog).
- smoke_m5.ps1: F3 viewer opens text, binary, empty, UTF-16 and a file held open for writing by another process (snapshot path); H/End/H and Esc work; F3 on a folder runs the size calculation; idle CPU 0 ms, working set 27.2 MB; Editor saved to the INI.

## Bottom bar (command line + F-key buttons), 2026-12-07
- Release exe: 694,784 bytes (+25 KB).
- smoke_bar.ps1: history (2 items) loaded from [CommandHistory]; `cd sub1` from the edit box and `cd ..` via Enter in the panel change the folder; invalid `cd \\server` leaves the app alive; `cmd /c echo ...> file` runs in the panel folder; internal `echo` falls back to `cmd.exe /K`; F3 View button opens the viewer; Alt+F4 Exit button closes with code 0; 6 commands saved and loaded again after a restart; idle CPU 0 ms.

## Menu bar + TC typing, 2026-12-07
- Release exe: 729,600 bytes (+35 KB).
- smoke_menu.ps1: 6 menus; typed characters go to the command line (`cd sub1` typed in the panel + Enter works); hidden files toggle 6 -> 5 -> 6 rows; Select Group `*.txt` dialog marks a.txt, c.txt, hid.txt; Select All + copy paths to clipboard; Change Attributes dialog sets Hidden on b.log; Desktop + Go Back; Source<->Target; Target=Source; Dark<->Normal writes Mode=light/dark; idle CPU 0 ms. smoke_bar.ps1 and smoke_m5.ps1 still pass.

## Drive bar + info bar, F11/F12, 2026-12-07
- Release exe: 765,952 bytes (+36 KB).
- smoke_drives.ps1: ".." and "\" info-bar buttons, current drive button -> root, D: and back to C: -> last folder on C:, Go Back; idle CPU 0 ms, 11 threads.
- smoke_shells.ps1: F11 starts cmd.exe, F12 starts powershell.exe (pwsh.exe is preferred when installed; not on this PC).
- Bug found by the smoke test and fixed: DrawTextW with an empty string (empty info bar before the first space reading) crashed in user32 (0xC0000005) in the release build. Empty strings are no longer drawn.
- Handled keys now drop only their own character (Num+ -> '+'), matched by value; the earlier "drop the next queued WM_CHAR" could eat a different typed character.
- smoke_all.ps1 runs all UI smoke tests (bar, menu, drives, shells, m5): all pass.

## Ideas from atlas-filemanager, measured (2026-12-08)
Dev PC: 32 logical CPUs, all drives SSD (2× NVMe, 1× SATA), warm cache, release builds.

- **Listing via GetFileInformationByHandleEx(FileIdExtdDirectoryInfo), 64 KB buffer** instead of FindFirstFileExW (FindExInfoBasic + LARGE_FETCH); FindFirstFileExW stays as the fallback (`examples/enum_exp.rs`, medians):

| | FindFirstFileExW | new `enumerate` |
|---|---|---|
| 100,000-file folder, full | 22.4 ms | 20.4 ms |
| Single-threaded walk of C:\Windows (54k dirs, 189k files) | 1,860 ms | 1,681 ms |
| Search `*.dll` over C:\ (556k dirs, 2.41M files), 8 threads | 6.5 s | 5.9 s |

  256 KB buffers were slower (2,009 ms for the walk). Same hit count before and after (237,235).
- **First listing batch 256 instead of 1,000:** no change (first batch ~8 ms either way; the first directory call dominates). Not adopted.
- **Context menu prewarm** (built and discarded on a background STA 600 ms after start): first long-press menu in a fresh process visible 968 → 635 ms after the press (median of 5; 500 ms of it is the long-press wait, so the shell's part went ~470 → ~135 ms). Cost: working set 25 → 55 MB once the shell extensions are loaded (they would load on the first menu anyway), idle CPU still 0 ms. Start-up to visible window unchanged (80-100 ms).
- **EcoQoS opt-out** (`SetProcessInformation(ProcessPowerThrottling)`): read back from outside as control=1 state=0. No measurable effect on this desktop; it matters for background windows on battery / efficiency power modes.
- **Seek-penalty detection** (`IOCTL_STORAGE_QUERY_PROPERTY`, no admin): reports false for all three SSDs here, None for network paths. On an HDD name search and folder sizes use 2 threads and content search 1. Not measured (no HDD on this PC).
- Release exe: 912,384 bytes.

## Copy engine vs IFileOperation (2026-12-08)
Dev PC: 32 logical CPUs (available_parallelism); C: Corsair MP700 PRO XT NVMe, D: Samsung 990 PRO NVMe, E: Samsung 870 EVO SATA. Release build of the committed `examples/copy_bench.rs`, median of 3, targets deleted between runs, sources written with real bytes. Small set = one folder of 2,000 x 4 KiB files (one top-level item); large = one 2 GiB file. IFileOperation runs with owner 0 and the flags `fileop` already uses. Within each run the new engine goes first, then IFileOperation (the order is fixed, not alternated); for the 2 GiB file the target is opened and flushed (`FlushFileBuffers`) after each copy and that time is added, for both engines.

| set | path | engine | median |
|---|---|---|---|
| 2,000 x 4 KiB folder | C: -> C: | new engine | 522 ms |
| 2,000 x 4 KiB folder | C: -> C: | IFileOperation | 3,852 ms |
| 2,000 x 4 KiB folder | C: -> D: | new engine | 160 ms |
| 2,000 x 4 KiB folder | C: -> D: | IFileOperation | 3,526 ms |
| 2 GiB file | C: -> C: | new engine | 525 ms |
| 2 GiB file | C: -> C: | IFileOperation | 957 ms |
| 2 GiB file | C: -> D: | new engine | 538 ms |
| 2 GiB file | C: -> D: | IFileOperation | 1,152 ms |

- Small files: the new engine is 7x (same disk) and 22x (C: -> D:) faster, as expected. Part of that gap is not engine speed: IFileOperation also builds its progress UI and undo records and runs shell hooks per item, and the new engine does none of that.
- Large file: the expected "within +/-10%" did not hold; the new engine is 1.8x (same disk) and 2.1x (C: -> D:) faster after the flush step. Not tuned. Treat this as unreliable as a speed claim. The two engines do not write the same way: the new engine copies files of 256 MiB and more with `COPY_FILE_NO_BUFFERING`, so its 2 GiB copy uses unbuffered I/O that bypasses the page cache and the flush has little left to do, while IFileOperation copies through the cache, so its time is mostly writing into the page cache plus whatever is still dirty when the flush runs. The first run of the new engine is also slower (749 and 831 ms) than the rest. The difference may come from these write paths, not from copy speed alone.
- Warm cache only: source files were just written and are in the page cache; cold-cache reads are not measured.
- Only 3 runs per cell, one machine.
## Archive browsing (2026-12-08)
Same dev PC. Release build of the committed `crates/sc-core/examples/archive_bench.rs`, median of 3. It times `build_index`, which is what entering an archive waits for before the first rows appear (the cache is not used, so each run reads the archive again). The archives are written to %TEMP% (C:) just before and are in the page cache.

| archive | index build, median |
|---|---|
| zip, 10,000 small files in 100 folders (1.4 MB) | 36 ms |
| tar.gz, 1,024 x 1 MiB files (1 GiB uncompressed, 950 MB compressed) | 2,262 ms |

- Re-measured after adding the tar header guard (review fix): 37 ms and 2,293 ms, within noise.
- A zip lists from its central directory, so the time grows with the entry count, not the data size.
- A tar.gz has no directory: listing has to decompress the whole stream (about 450 MB/s here, single-threaded gzip). The listing runs on a worker thread (leaving the archive before it is ready cancels the read), and the index is cached (8 archives, checked against size and modified time), so going back into the same archive is instant.
- Release exe: 1,150,464 bytes before (commit 9976e16), 1,911,808 bytes after (+761,344 bytes, +66%). The growth is the decompressors (deflate, deflate64, bzip2, LZMA/XZ, 7z), all pure Rust; the exe still needs no DLLs beyond Windows.

## RAR archives (2026-12-08)
Same dev PC. Release build of `crates/sc-core/examples/archive_bench.rs` (median of 3), which now also writes RAR archives with `rars` (a dev-dependency only) and times `build_index` and one extraction.

| what | median |
|---|---|
| index of a RAR5 with 10,000 small files in 100 folders (stored, 0.6 MB) | 73 ms |
| extract one 128 MiB member of a compressed RAR5 (73 MB archive) | 316 ms (about 405 MiB/s) |

- Listing a RAR reads headers only; 10,000 entries take about twice the zip time.
- The archives were written by `rars`, not by WinRAR (none on this PC); its compression differs from WinRAR's, so the extraction speed is indicative only. No comparison with 7-Zip: none is installed.
- Release exe: 1,947,136 bytes before (the rename, commit 38bdedb), 3,517,440 bytes after (+1,570,304 bytes, +81%). The growth is the RAR decoder family (RAR 1.3 to 7 codecs, filters, PPMd), AES/SHA/HMAC for encrypted archives and BLAKE2sp. Still one file with no DLLs.
- Then the release profile switched from `panic = "abort"` to `panic = "unwind"` (review fix: a decoder panic on a hostile archive is caught and reported instead of ending the program and its copy jobs): 4,566,016 bytes (+1,048,576, unwind tables). Total growth from RAR support and unwinding: +2,618,880 bytes.

## Writing into zip archives (2026-12-08)
Same dev PC. Release build of `crates/sc-core/examples/archive_bench.rs zipwrite`, median of 3. It times `zip_write::rewrite` with one `AddFile` of a small file: the whole archive is rewritten into a temp file next to it (every other entry copied raw, without recompressing) and swapped in with `ReplaceFileW`. The archives are written to %TEMP% (C:, NVMe) just before and are in the page cache.

| archive | add one small file, median |
|---|---|
| zip, 10,000 small files in 100 folders (1.4 MB) | 80 ms |
| zip, 8 x 128 MiB deflated files (1 GiB uncompressed, 950 MB) | 741 ms (about 1,220 MiB/s of archive) |

- A rewrite costs one read and one write of the archive, so adding to a large zip takes as long as copying it. With many entries the per-entry work (central directory, local headers) dominates: 10,000 entries take about 8 us each.
- Warm cache, one machine, 3 runs.
- Release exe: 4,588,032 bytes before (commit fe1f69d, the branch point), 5,013,504 bytes after (+425,472 bytes, +9%). The growth is the zip writer with its deflate compressor and the write paths in the copy engine and the UI.
