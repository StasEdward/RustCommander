# RAR archives as folders

Date: 2026-12-08. Status: draft for approval.

## Intent

Rust Commander already opens zip, 7z and tar archives like folders, read-only
(`docs/superpowers/specs/2026-12-08-archive-browse-design.md`). The user wants RAR to work
the same way, as in Total Commander. RAR is the format people meet most often in
downloads, and it is usually split into volumes and often password-protected. So the first
version includes volume sets and passwords.

Everything the archive design promises stays true for RAR: browse like a folder, Enter /
F3 / F4 from a private temp copy, F5 through the copy engine, nothing ever written into an
archive.

## Goals

1. **Enter a RAR like a folder.** Enter on `x.rar` (also `x.part1.rar`, `x.part3.rar`,
   `x.r00`) opens it in the same tab, with the same navigation, history, tabs, sessions,
   columns, marking, filter and quick search as other archives.
2. **Volume sets.** Entering any volume of a set opens the whole set: names
   `x.part1.rar, x.part2.rar...` (new style) and `x.rar, x.r00, x.r01...` (old style).
   Files split across volumes appear once, with their full size.
   - When volumes are missing, everything that lies wholly in the present volumes is listed
     and can be extracted. Files that need a missing volume are listed too; opening or
     copying one fails with "Volume missing: x.part4.rar" (the first missing file name).
3. **Passwords.**
   - **Encrypted names** (the archive cannot be listed without the password): Enter asks
     for the password in a small dialog (masked field, OK, Cancel). A wrong password asks
     again, saying it was wrong. Cancel leaves you where you were.
   - **Encrypted files, names visible**: the archive lists normally; encrypted files show
     as usual. Enter / F3 / F4 / F5 on them asks for the password first (once per archive,
     see 4), then extracts. A wrong password asks again for Enter/F3/F4; in an F5 job a
     wrong password is a normal per-file error ("Wrong password") with Retry/Skip, and
     Retry asks for the password again.
4. **The password is remembered while a tab shows that archive** (the set's first
   volume): going into folders inside it, F3 on several files, or F5 does not ask again.
   When no tab shows the archive any more, it is forgotten. A running F5 job keeps its own
   copy until it ends.
5. **Open, view, edit, copy out** exactly as for the other formats, including Esc to cancel
   an open, pause/cancel/conflicts in F5, free-space check, Mark of the Web, dates and
   attributes.
6. **Formats:** every RAR version `rars` reads (RAR 1.3 to RAR 7), solid or not, stored or
   compressed, RAR4 and RAR5 encryption. RAR SFX `.exe` files open with Ctrl+PgDn (Enter
   still runs an `.exe`).

## Non-goals

- Writing RAR archives or anything into them (step 2 of the archive work is zip only).
- Passwords for zip and 7z. The dialog and the way the password travels are built so they
  can be reused, but zip/7z keep refusing encrypted entries in this step.
- Repairing damaged archives or using recovery records/volumes (`.rev`).
- Showing archive comments.
- Saving passwords anywhere (INI, registry, logs, temp files).

## Anti-goals

- **No password leaves memory.** Not in the INI, history, window titles, error texts, debug
  output or crash dumps we write; the text field is masked.
- **No unbounded memory from a hostile RAR.** A tiny archive must not make us allocate
  gigabytes: header count and size, dictionary size and buffered decoding are all capped
  (values in "Limits").
- **No writing outside the target**, same as other formats: RAR names go through
  `archive::names` like every other format.
- **No freezing the UI.** Listing, password checks (key derivation can take a second or
  more) and extraction run on worker threads.
- **Not slower than it must be.** Only solid archives and split files force a pass from the
  start; a plain RAR extracts single files directly.

## Approaches

1. **`rars` crate, pure Rust (chosen by the user).** Apache-2.0, reads RAR 1.3 to 7, solid,
   volumes, RAR4/RAR5 encryption, streaming readers with integrity checks, cancellation and
   limits. Keeps the exe a single file with no C++ toolchain. Risk: a young decoder
   ("could use more testing at volume"). Mitigation: it is wrapped in our own
   `archive::rar_reader` module, so the backend can be replaced, and it is tested against
   real archives made by WinRAR/rar (fixtures in the repo).
2. **`unrar-ng`, the official RARLAB UnRAR C++ sources compiled into the exe.** The
   reference decoder, most compatible. Costs a C++ compiler in every build and in CI, the
   UnRAR license text in releases, and a strictly sequential API. Kept as the fallback if
   `rars` fails on real archives.
3. **External 7z.dll or unrar.exe.** Rejected: the exe would no longer work on its own.

## How it fits (decided)

- **A new format `Format::Rar`** next to Zip, SevenZ and the tar family. Detection:
  - by name: `.rar`, `.rNN` (two digits);
  - by content: `Rar!\x1a\x07\x00` (RAR 1.5-4) and `Rar!\x1a\x07\x01\x00` (RAR 5/7) at
    offset 0; the 4-byte `RE~^` (RAR 1.3) only when the name says `.rar`; for Ctrl+PgDn
    on `.exe`/`.sfx`, the SFX scan (`rars::find_archive_start`, first 8 MiB).
- **The archive identity is the file the user entered** (path bar, history, sessions, the
  cache key). The reader finds the set from it: it opens the entered file, and if it is a
  volume, finds the first volume and the following ones by the naming rules (`rars`
  parses names; finding files on disk is ours). The cache stamp covers every volume
  (size and modified time of each), so replacing any volume rebuilds the index.
- **Listing** fills the existing `RawEntry` list: names (RAR5 UTF-8; RAR4 Unicode when
  present, else OEM code page via `MultiByteToWideChar(CP_OEMCP)`; `\` and `/` both split),
  unpacked size, modified time (rars gives the instant; RAR4 DOS times are local-zone),
  Windows attributes (DOS-attribute archives) or read-only from Unix modes, directories,
  encrypted flag.
  - Links follow the tar rules: symlinks and junctions are listed, never extracted;
    RAR5 hard links and file copies resolve to their target's data.
  - Service blocks (NTFS streams, ACLs, comments) are not entries.
- **Locator:** a new `Locator::Rar(usize)` = the member's index in the (volume-folded)
  member list.
- **Extraction**, three cases:
  1. *Plain member, non-solid archive, not split:* read it directly
     (`Archive::open_member` gives a `Read`) into the existing `write_entry`. Lanes work in
     parallel as for zip.
  2. *Solid archive:* one ordered pass (`extract_with_control`); members not wanted are
     decoded into a sink (solid data cannot be skipped); the pass stops after the last
     wanted member or on Cancel. F5 uses the existing one-lane sequential path
     (`archive_is_sequential` is true for solid RAR).
  3. *Volume set:* a pass over the set (`extract_volumes_to_with_options`); wanted members
     stream to us, the rest go to a sink; it stops after the last wanted one. A non-solid
     set with nothing split still uses case 1 per volume. Cost noted: F3 on one split file
     reads the set up to that file.
  - `rars` pushes bytes into a `Write`; our engine pulls from a `Read`. A small bridge runs
    the pass on its own thread and hands bytes through a bounded channel to a `Read` that
    the existing `write_entry` consumes. The member's integrity result (CRC/BLAKE2, wrong
    password) arrives at its end: a failure becomes a read error, so `write_entry` deletes
    the partial file as it does today; success becomes end-of-file.
  - Our existing finish step sets date, attributes and Mark of the Web; `rars` does not
    stamp MotW for callback writers, so nothing changes there.
- **Passwords travel explicitly** with each request that reads the archive: listing, open
  (Enter/F3/F4) and the F5 job (`JobSpec`). The UI keeps them per archive (first volume
  path) in memory while a tab shows that archive. The index cache never serves an index
  built with a password to a request without the same password.
- **New error codes** with texts: password required (internal, triggers the dialog),
  "Wrong password", "Volume missing: <name>", "Needs more memory than allowed (dictionary
  of N GB)".

## Limits

Set on every `rars` read (`ArchiveReadOptions`):

- header count: 1,000,000; header bytes: 256 MiB;
- RAR5/7 dictionary: 4 GiB (larger fails with the memory error above);
- buffered RAR5 decode: the crate default (16 MiB), with streaming above it;
- member output: the declared size (our `write_entry` cap stays as well).

## Left to the builder

- Module layout inside `archive/` (expected: `rar_reader.rs` for listing and volume
  discovery, the extraction cases in `extract.rs`), and the bridge's channel size.
- The password dialog's look, built like the existing dialogs (DPI, dark theme).
- How the listing's cancel flag reaches `rars` (`ReadCancellation`).
- RAR test fixtures, committed under `crates/sc-core/tests/data/rar/`: small archives
  copied from the `rars` test suite (`tests/fixtures/`, Apache-2.0; provenance in its
  `LICENSES.md` and per-folder READMEs), preferring ones made by a real RAR encoder, with
  a NOTICE file naming the source. Needed: RAR4 and RAR5, solid, volume sets new and old
  style, encrypted names, encrypted files, a symlink, a hard link, an OEM-named RAR4.
  Third-party fixtures in that suite (libarchive BSD-2, rarfile ISC) only with their own
  attribution. WinRAR is not installed on the dev PC and is not needed.
- Measurements for `docs/metrics.md`: exe size before/after, listing time of a large
  RAR, extraction speed vs 7-Zip on the same file.

## Decisions after review

1. **Encrypted names stay off disk (user's decision).** A tab inside an archive whose
   names are encrypted is saved in the session as the archive's folder with the cursor on
   the archive, so no inner name reaches the INI and no password is asked at start-up.
   The tab's in-memory history may hold inner paths (it is never saved).
2. **Decrypted temp copies are not reused without the password** (my call). A temp copy
   of an encrypted entry is reused only for a request that carries the password; when the
   password is forgotten (no tab shows the archive), its temp copies are deleted. Copies
   of unencrypted entries keep the existing reuse rule.
3. **Memory with parallel lanes** (my call). The 4 GiB dictionary cap stays per decoder.
   An F5 job from a RAR whose members use a dictionary above 256 MiB runs on one lane;
   smaller dictionaries use the normal lanes. Enter/F3/F4 already run one extraction per
   panel.
4. **Wrong password versus damage** (my call).
   - Where `rars` can check the password without decoding (RAR5 with a check value,
     header-encrypted RAR4), it is checked first, on the worker thread, and a wrong one
     gives "Wrong password" at once.
   - Where it cannot (RAR 1.3-4 encrypted files, RAR5 without a check value), a checksum
     failure on an encrypted member reads "Wrong password or the archive is damaged".
     Enter/F3/F4 then ask again; the user stops with Cancel, there is no try limit.
   - In F5 such a failure is a per-file error; Retry asks for the password again. On a
     solid archive or volume set, Retry restarts the pass from the start (accepted cost).
