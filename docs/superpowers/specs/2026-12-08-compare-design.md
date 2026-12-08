# Folder compare, sync and file compare (design, 2026-12-08)

The user asked for "folder compare and sync with differences highlighted in the panels" and
"file compare by content, text and hex", and left the design to the builder ("Делай сам").
Every decision below is the builder's call, modelled on Total Commander.

## 1. Folder compare in the panels (Shift+F2)
- Compares the folders shown in the two panels (disk folders only; refused inside archives
  and when both show the same folder). Shift+F2 again turns it off.
- Names match case-insensitively. For each entry of each panel:
  - **only here** (no entry with that name on the other side); a file against a folder of
    the same name **differs**;
  - files on both sides: times within 2 s (FAT precision) → **same** if sizes match, else
    **differs**; otherwise **newer** / **older**;
  - folders on both sides: compared recursively on a worker thread → **same** or **differs**
    (unknown until done).
- Colors (text): only here = blue, newer = green, differs = orange, older = dim; same keeps
  the normal color. A marked entry keeps the marked color. Nothing is marked automatically.
- The footer says "Compare: N only here, N newer, N differ" while it is on.
- Compare stays on while both panels show the compared folders: a refresh (watcher, after a
  copy) compares again; navigating either panel elsewhere turns it off in both.

## 2. Synchronize (Ctrl+Shift+F2, Commands menu)
- Compares the two folders recursively on a worker thread (Esc cancels), then asks:
  "Synchronize A and B? To the right: N items (size). To the left: N items (size).
  Same time, different size (left alone): N. Nothing is deleted."
- To one side goes: items only on the other side (a folder as a whole) and files newer there
  (2 s tolerance). Files that differ with the same time are not touched (no direction).
- Copying uses the copy engine: one job per direction, sources = the exact list, new target
  `Target::Mirror { from, to }` (each source goes to the same relative path under `to`),
  overwrite without asking (the list already says which files win).
- Reparse points (junctions, symlinked folders) are not followed: reported as skipped.

## 3. File compare (Ctrl+Shift+F3, Files menu)
- Which files: two marked files in the active panel; else the file under the cursor in each
  panel; else the cursor file and the file with the same name in the other panel.
- A window like the viewer, two panes side by side, one scroll position.
- **Text mode**: line diff (Myers), aligned rows with gaps; changed lines highlighted
  (removed/added/changed background). Encodings as in the viewer (UTF-8/UTF-16 BOM, ANSI).
- **Hex mode**: both files by offset, 16 bytes per row and side, differing bytes highlighted.
  Starts in hex when either file looks binary (NUL in the first 64 KiB).
- Keys: Esc closes, H/Tab text↔hex, N / Shift+N (and F8 / Shift+F8) next/previous
  difference, arrows, PgUp/PgDn, Home/End, wheel. Status: number of differences or
  "Files are identical".
- Limits: files over 64 MiB (or binary) open in hex only, and the status line says why; a
  diff that runs into its 2 s deadline is shown as computed (valid, maybe coarser) with the
  note "diff simplified". Loading and comparing run on a worker; the window opens at once
  and Esc stops it. The changed part of a changed line is highlighted, and jumping to it
  scrolls it into view (lines are shown up to 65,536 characters).

## Approaches
- Sync through `OverwriteOlder` copy jobs: rejected; its strict time comparison copies
  FAT-rounded files back and forth.
- Sync with one job per folder: many progress windows; rejected for `Target::Mirror`.
- A separate "Synchronize dirs" window with a tree (TC): more work; the panels already show
  one level, and sync of the whole tree is one command.
