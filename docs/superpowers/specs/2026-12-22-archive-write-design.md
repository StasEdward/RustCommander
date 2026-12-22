# Writing into existing 7z and tar archives

Date: 2026-12-22. Status: approved.

## Intent

The user's request: "Writing into existing 7z and tar archives. Creating new archives and
changing zip already works." Inside a 7z or a tar, every panel operation that works in a zip
should work too, so that the user does not have to unpack and pack an archive to change one
file in it. This is the last open archive item of the README's roadmap.

## Goals

1. **The operations of zip, in 7z, tar, tar.gz, tar.bz2 and tar.xz** (all extensions the app
   opens, and archives entered with Ctrl+PgDn):
   - F5/F6 from disk into the archive, F5/F6 between folders of one archive, F6 out of it;
   - F7, Shift+F6 and the in-place click rename, F8 (with zip's "no Recycle Bin" question);
   - F4 with "Update ... in ...?" and the exit question about unsaved edits;
   - drag and drop into the archive, where zip accepts it.

   Dialogs, masks, conflict questions, progress window, pause, cancel, the F2 queue and the
   refresh of the panels are the ones zip uses.
2. **The original survives.** After an error, a cancel or a full disk the archive is byte for
   byte what it was and no temporary file is left. After a crash or a power cut the archive is
   whole (the old or the new one); a leftover temporary file is removed by the next write into
   that archive (local disks only, as for zip).
3. **What was not changed keeps its data and metadata** (see "What survives a rewrite").
4. **An encrypted 7z stays encrypted.** Files added to it are encrypted with its password.
5. **Clear refusals.** What cannot be changed says why, before any long work where possible.

## Non-goals

- RAR: stays read-only.
- Alt+F5 onto an existing 7z or tar: still asks to replace it. Files are added with F5.
- Any change to what zip does: files added to a zip are still not encrypted.
- Copying from one archive into another, attributes and properties inside archives.
- Choosing a compression level or method for a change; changing a password.
- 7z volumes and self-extractors, tar.zst and other formats the app does not open.

## Anti-goals

- An archive that lost something the user did not touch, silently.
- An encrypted 7z that gets plain files without a word.
- A move that deletes a source whose data is not safely in place.
- A window that freezes during a rewrite.

## Approaches

1. **Rewrite beside the original, copying what is unchanged as it is stored** (picked by the
   user). 7z: whole compressed blocks are copied. tar: whole entries, headers included, are
   copied. Costs one pass over the archive per operation, and a new compression for tar.gz,
   tar.bz2 and tar.xz.
2. **Append in place.** Instant for additions to a plain tar or a 7z, but a crash can ruin the
   archive, compressed tars cannot be appended to, and delete and rename need a rewrite
   anyway. Dropped.
3. **Unpack to a temporary folder and pack again.** Simple, but slow, needs the unpacked size
   on disk, and loses tar modes, owners and links. Dropped.

## Decided behaviour

### Common

- One operation is one rewrite: the whole selection goes in at once.
- The new archive is written next to the old one as `<name>.rc-tmp-<pid>-<n>`, flushed, and
  swapped in the way zip does it (`ReplaceFileW`, with zip's fallback and recovery).
- The archive's read/write gate and the order "extract or write first, delete after" of moves
  are zip's. So is what happens when the archive changed on disk since it was listed: F6 out
  removes nothing, F4 says so in its question, and the other operations work on the archive as
  it is now. The job itself decides from that archive whether it needs a password.
- Changes name entries by the path the panel shows, as in zip, so names the listing had to
  alter or number (`x (2)`) reach the right entry. New names are stored with `/`.
- Free space is checked first: the archive's size plus the bytes added. A compressed tar can
  still outgrow that; a full disk later is an ordinary error with the original intact.
- Removing the last entry leaves a valid empty archive that the app opens.
- Entries the panel hides go along with their folder when it is deleted or renamed. F6 out
  never removes an entry it did not extract: devices, FIFOs and links stay in the archive with
  their folders, and the job's summary says that something stayed.
- F5/F6 between folders of one archive leaves symbolic links where they are and lists them as
  not copied, as in zip. Shift+F6 on a folder takes everything in it.

### 7z

- Blocks without a changed file are copied without unpacking. A rename or F7 unpacks
  nothing (but for blocks without CRCs, see Constraints). Added files form new blocks, made
  as Alt+F5 makes them (LZMA2, "Normal", solid
  blocks of at most 256 MB).
- A block that loses a file (deleted, replaced or moved out) is unpacked and packed again
  without it, as one solid block: LZMA2 "Normal", or stored if it was stored. If all its
  files go, the block is simply left out. A file copied within the archive is packed anew.
- A block that is needed unpacked but uses a method the app cannot read is refused with the
  existing "compression method that is not supported" text. Copying such a block works.
- Bytes after the end of the 7z (an appended signature, for example) are refused, as for tar.
- Header properties the crate does not know are dropped: it gives no way to see them.
- Before the swap the new archive's list of contents is read back and must hold the expected
  number of entries.

### Encrypted 7z

- An archive counts as encrypted when its names or any of its files are.
- Adding a file (F5, F6, F4 save-back) encrypts it with the archive's password, and names that
  were encrypted stay so. Replacing an encrypted file therefore needs no warning that the new
  version loses its password; zip keeps that warning.
- The password is asked for before the job if it is not known and the operation needs it:
  adding files, and F8 or F6 out that repacks part of an encrypted block. F7, renames, and
  deletes that drop whole blocks do not need it when the names are not encrypted. The one
  exception is an encrypted block with an entry without a CRC: it cannot be copied as it is
  (see Constraints), so any change to such an archive needs the password.
- The password is checked against the archive (its encrypted names, else one encrypted block)
  before anything is written: a mistyped one must never encrypt new files. A wrong one is the
  existing error, whose Retry asks again.
- A repacked block stays encrypted if it was, and plain if it was plain.

### tar

- Untouched entries are copied as stored: header blocks, extended (GNU and PAX) headers, data.
- Added files get what Alt+F5 gives them: a GNU header, mode 0644 (0444 for read-only files),
  folders 0755, owner 0, the modification time in whole seconds.
- A file that takes the place of another one (F5 over it, F4 save-back) keeps the mode, owner and
  group of that one; a read-only source takes the write bits away. It moves to the end.
- A rename changes the stored name only, with a long-name header where it does not fit.
- **Hard links.** When a file that hard links point to is deleted, replaced or moved out, its
  data goes to the first remaining link, which becomes the file; the others point to it. When
  such a file or a folder above it is renamed, the links follow. Symbolic links keep their
  target text, as on disk.
- Compressed tars are always compressed anew as a whole: gzip and xz level 6, bzip2 with the
  level the old file was made with. xz uses up to 4 threads and 8 MB blocks (so does a repacked
  7z block): with 24 MB blocks a Cancel near the end waited up to 20 s.
- **One tar compressed as several streams** (`pbzip2` writes these) is read to its end, when
  listing and extracting too. Today only the first stream is read, and a rewrite based on that
  would lose the rest. Zero padding after the last stream is accepted.
- Data other than zeros after the end of the tar or after its last stream is refused: a
  rewrite would drop it. That includes two tars joined into one file: the first is listed, as
  today, and the archive cannot be changed.

### Refused, with a message

| Case | Message |
|---|---|
| RAR | "RAR archives are read-only" |
| The archive file has the read-only attribute | "The archive file is read-only; it was not changed" |
| Damaged archive | "The archive is damaged" (exists) |
| A change touches one of several entries with one name, or names differing only in case | The existing duplicate-names text |
| Data after the end of a tar or a 7z | "The archive has data after its end; it was not changed" |

- Duplicate names that a change does not touch are no obstacle in 7z and tar: all are kept.
- A listing still opens an archive with data after its end; only changing it is refused.

## What survives a rewrite

| | 7z | tar |
|---|---|---|
| Data of untouched files | the same compressed bytes, or the same contents in a repacked block | same bytes |
| Modification, creation, access times | yes | all the header holds |
| Attributes | yes, Unix mode bits included | mode, owner, group, their names |
| Links | yes | symbolic and hard, see above |
| Devices, FIFOs, sparse files, extended headers | - | yes |
| Order of entries | files with data: yes; folders and empty files may move | yes; new entries at the end |

The archive file's own attributes, permissions and Mark of the Web stay, as for zip. The
original file name and date in a gzip header are not kept.

## Constraints

- `sevenz-rust2` 0.25 has `ArchiveWriter::push_raw_block`. A throwaway test (2026-12-22)
  copied encrypted solid blocks without a password, renamed entries and added a file; times,
  attributes and encrypted names were right afterwards. It refuses a block that has an entry
  without a CRC: such a block is repacked.
- The `tar` crate hands out parsed entries; copying entries as stored needs the raw header
  blocks (`HeaderGuard` in `tar_reader.rs` already follows them).
- Measured on 100 MB of source text (32-thread PC, release build):

  | | Speed | Size |
  |---|---|---|
  | gzip 6 | 193 MB/s | 13.3 MB |
  | bzip2 9 | 29 MB/s | 10.9 MB |
  | xz 6, 1 thread | 5.6 MB/s | 5.3 MB |
  | xz 6, 4 threads, 24 MB blocks | 18 MB/s | 5.9 MB |
  | xz 6, 8 threads, 24 MB blocks | 20 MB/s | 5.9 MB |

- Zip's code: `zip_write.rs` (changes, matching, swap), `copy/job.rs` (`run_archive_write_with`,
  `move_out_of_zip`, `write_changes`), and the zip checks in `window.rs` and `window/drag.rs`.
- No new crate.

## My calls, for the user to check

- F6 out leaves devices, FIFOs and links in the archive; F5/F6 within one archive leaves
  symbolic links behind, as zip does.
- Two joined tars and a 7z with data after its end cannot be changed.
- The read-only attribute is checked for zip too if a zip write fails on it today (at the end,
  after all the work); otherwise zip is left alone.
- Repacked 7z blocks become LZMA2 whatever they were packed with, stored ones excepted.
- The site's table of formats, the README and `docs/PLAN.md` are updated in the same branch.

## Left to the builder

- Modules and names: the change list, the matching and the swap are to be shared with zip,
  not copied.
- How a block is unpacked and packed at the same time, and how copies within a compressed tar
  are made (a second pass over the old archive is enough).
- How the job counts progress; the window must move during a rewrite of a large archive and
  react to pause and cancel within a second or so; xz and LZMA2 packing on several threads first
  ends the blocks it holds, a few seconds (`docs/metrics.md`).
- How long names are written into an entry that has PAX headers.

## Tests

- Unit tests per format and operation, read back with the app's own readers: contents, times,
  attributes, modes, owners, links, order; copied 7z blocks and tar entries compared byte for
  byte. Solid, stored and encrypted 7z (names hidden and not); long and non-ASCII names; PAX,
  GNU and sparse entries; several streams; an emptied archive.
- Failures: a source that cannot be read, cancel in each phase, a damaged archive, a wrong
  password, data after the end. Each leaves the original byte-identical and no temporary file.
- Interoperability: `tar`, `xz` and `bzip2` from Git for Windows and Windows' own `tar.exe`
  list and unpack the results.
- `scripts/smoke_archivewrite.ps1`, modelled on `smoke_zipwrite.ps1`: F5, F7, Shift+F6, F8, F6
  out and F4 save-back in a 7z and a tar.gz, and a refusal in a RAR.
- The existing archive smoke tests, all workspace tests, clippy with `-D warnings` and the
  format check still pass.
