//! Extracting entries from archives to files: streamed in chunks, never more than the
//! entry's declared size, with the copy engine's pause and cancel, the entry's date and
//! attributes, and the archive's Mark of the Web.

use super::index::{ArchiveIndex, IndexEntry, LinkKind, Locator};
use super::{
    E_DAMAGED, E_ENCRYPTED, E_UNSUPPORTED, Format, io_hr, open_read, sevenz_reader, tar_reader,
};
use crate::copy::file::{Control, Counters, E_ABORTED};
use crate::entry::{ATTR_HIDDEN, ATTR_READONLY, ATTR_SYSTEM};
use crate::path::WPath;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::sync::atomic::Ordering;

/// A symbolic link inside an archive is listed but never extracted.
pub const E_LINK_NOT_COPIED: i32 = 0xA000_0014_u32 as i32;

/// Bytes moved per read/write; pause and cancel are checked between chunks.
pub const CHUNK: usize = 256 << 10;

thread_local! {
    /// The chunk buffer of this thread between two entries: a fresh zeroed one for every
    /// entry costs more than writing a small file.
    static SPARE_CHUNK: std::cell::Cell<Vec<u8>> = const { std::cell::Cell::new(Vec::new()) };
}

/// A `CHUNK` of scratch bytes on loan from the thread, given back when dropped. It holds
/// whatever the last entry left there: only what a read has just filled may be used.
struct ChunkBuf(Vec<u8>);

impl ChunkBuf {
    fn take() -> Self {
        let mut buf = SPARE_CHUNK.take();
        if buf.len() != CHUNK {
            buf.resize(CHUNK, 0);
        }
        ChunkBuf(buf)
    }
}

impl Drop for ChunkBuf {
    fn drop(&mut self) {
        SPARE_CHUNK.set(std::mem::take(&mut self.0));
    }
}

impl std::ops::Deref for ChunkBuf {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl std::ops::DerefMut for ChunkBuf {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

type ZipReader = zip::ZipArchive<BufReader<std::fs::File>>;

/// Parsed archives kept for one job (or one open) and dropped with it: a zip's readers (a
/// job's lanes take one, extract, and give it back, so a large zip is not re-parsed for
/// every file) and the opened RAR set (its volumes stay open only while the pool lives).
/// One pool serves one archive.
#[derive(Default)]
pub struct ZipPool {
    free: std::sync::Mutex<Vec<ZipReader>>,
    /// The zip's central directory, parsed by the first reader and shared by the rest:
    /// each lane needs a file handle of its own, not its own copy of every entry (some
    /// 300 bytes each, times eight lanes).
    catalogue: std::sync::Mutex<Option<std::sync::Arc<zip::read::ZipArchiveMetadata>>>,
    /// Central directories parsed for this pool.
    #[cfg(test)]
    parses: std::sync::atomic::AtomicUsize,
    rar: std::sync::Mutex<Option<std::sync::Arc<super::rar_reader::RarSet>>>,
}

/// A zip's parsed central directory, to give a later pool of the same unchanged archive
/// (`ZipPool::with_catalogue`): opening one entry after another (F3) then parses it once.
#[derive(Clone)]
pub struct ZipCatalogue(std::sync::Arc<zip::read::ZipArchiveMetadata>);

impl ZipCatalogue {
    /// How many entries it holds (what it costs to keep: some 150 bytes each).
    pub fn entries(&self) -> usize {
        self.0.len()
    }

    /// Whether both are the one same parse.
    pub fn same(&self, other: &ZipCatalogue) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl ZipPool {
    /// A pool that starts from `catalogue`, parsed earlier from this same archive as it is
    /// now: the caller checks that the archive's stamp is the one it was parsed with.
    pub fn with_catalogue(catalogue: Option<ZipCatalogue>) -> ZipPool {
        let pool = ZipPool::default();
        *pool
            .catalogue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = catalogue.map(|c| c.0);
        pool
    }

    /// The zip catalogue this pool has parsed or was given, if any.
    pub fn catalogue(&self) -> Option<ZipCatalogue> {
        self.catalogue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .map(ZipCatalogue)
    }

    /// The RAR set of `archive`, opened on first use (given up once `stop` says so).
    pub(crate) fn rar_set(
        &self,
        archive: &WPath,
        password: Option<&super::Password>,
        stop: &dyn Fn() -> bool,
    ) -> Result<std::sync::Arc<super::rar_reader::RarSet>, i32> {
        let mut slot = self
            .rar
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(set) = slot.as_ref() {
            return Ok(set.clone());
        }
        let (set, _, _) = super::rar_reader::open_listed(archive, password, stop)?;
        let set = std::sync::Arc::new(set);
        *slot = Some(set.clone());
        Ok(set)
    }

    fn take(&self) -> Option<ZipReader> {
        self.free
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop()
    }

    /// A reader of the zip `archive`: one given back, or a new one on the catalogue the
    /// pool already has, or (the first) one that parses it. Lanes that start together wait
    /// here for the one that parses.
    fn reader(&self, archive: &WPath) -> Result<ZipReader, i32> {
        if let Some(za) = self.take() {
            return Ok(za);
        }
        let file = BufReader::new(open_read(archive).map_err(|e| io_hr(&e))?);
        let mut catalogue = self
            .catalogue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(parsed) = catalogue.as_ref() {
            // SAFETY: the function is unsafe only to say that the reader and the metadata
            // must be of one archive, or reads fail or give other data (no memory is at
            // stake). They are: the pool serves one archive, and every extraction first
            // checks that its file is still the one the index was read from.
            return Ok(unsafe { zip::ZipArchive::unsafe_new_with_metadata(file, parsed.clone()) });
        }
        #[cfg(test)]
        {
            ZIP_PARSES.with(|n| n.set(n.get() + 1));
            self.parses.fetch_add(1, Ordering::Relaxed);
        }
        let za = zip::ZipArchive::new(file).map_err(|_| E_DAMAGED)?;
        *catalogue = Some(za.metadata());
        Ok(za)
    }

    fn give(&self, za: ZipReader) {
        self.free
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(za);
    }
}

/// Extracts the file at `inner` to `dst`, which must not exist. A failed or cancelled
/// extraction leaves no file behind and adds nothing to `counters.bytes_done`.
pub fn extract_entry(
    archive: &WPath,
    index: &ArchiveIndex,
    inner: &[u16],
    dst: &WPath,
    ctl: &Control,
    counters: &Counters,
) -> Result<(), i32> {
    extract_entry_with(
        archive,
        index,
        inner,
        dst,
        ctl,
        counters,
        &ZipPool::default(),
        None,
    )
}

/// An archive HRESULT carried through `std::io::Error` by readers that feed `write_entry`
/// (a RAR member's wrong password, a missing volume...), so it is reported as itself and
/// not as plain damage.
#[derive(Debug)]
pub(crate) struct ArchiveHr(pub i32);

impl std::fmt::Display for ArchiveHr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "archive error {:#x}", self.0)
    }
}

impl std::error::Error for ArchiveHr {}

/// The archive HRESULT an I/O error from an archive reader stands for, if it carries one.
pub(crate) fn carried_hr(e: &std::io::Error) -> Option<i32> {
    e.get_ref()
        .and_then(|inner| inner.downcast_ref::<ArchiveHr>())
        .map(|h| h.0)
}

/// Whether a read error from an archive's data is damage (what extraction reports as
/// `E_DAMAGED`): not a wrong password or a missing volume, which another try can fix.
pub(crate) fn is_damage(e: &std::io::Error) -> bool {
    e.kind() != std::io::ErrorKind::Interrupted && carried_hr(e).unwrap_or(E_DAMAGED) == E_DAMAGED
}

/// `extract_entry` reusing parsed zips from `zips` (one pool per archive), with the
/// archive's password if it has one. A panic in a decoder (a bug a hostile
/// archive can reach) is reported as damage, with no file left behind.
#[allow(clippy::too_many_arguments)]
pub fn extract_entry_with(
    archive: &WPath,
    index: &ArchiveIndex,
    inner: &[u16],
    dst: &WPath,
    ctl: &Control,
    counters: &Counters,
    zips: &ZipPool,
    password: Option<&super::Password>,
) -> Result<(), i32> {
    super::guarded(|| extract_unguarded(archive, index, inner, dst, ctl, counters, zips, password))
}

#[allow(clippy::too_many_arguments)]
fn extract_unguarded(
    archive: &WPath,
    index: &ArchiveIndex,
    inner: &[u16],
    dst: &WPath,
    ctl: &Control,
    counters: &Counters,
    zips: &ZipPool,
    password: Option<&super::Password>,
) -> Result<(), i32> {
    let entry = index.get(inner).ok_or(E_NOT_FOUND)?;
    check_extractable(entry)?;
    check_unchanged(index)?;
    let result = match entry.locator {
        Locator::Zip(i) => {
            let mut za = zips.reader(archive)?;
            let result = match open_zip(&mut za, i, password) {
                Ok(mut f) => write_entry(&mut f, entry, archive, dst, ctl, counters),
                Err(hr) => Err(hr),
            };
            zips.give(za);
            result
        }
        // One byte range in a plain tar (a sparse file is not: it goes the long way below).
        Locator::Tar {
            data_offset,
            sparse: false,
            ..
        } if index.format == Format::Tar => {
            let mut file = BufReader::new(open_read(archive).map_err(|e| io_hr(&e))?);
            file.seek(SeekFrom::Start(data_offset))
                .map_err(|e| io_hr(&e))?;
            write_entry(
                &mut file.take(entry.entry.size),
                entry,
                archive,
                dst,
                ctl,
                counters,
            )
        }
        Locator::Tar { .. } | Locator::SevenZ(_) => {
            // Compressed tar, 7z and sparse files can only be read front to back: one pass
            // that stops at this entry (or at Cancel).
            let mut result = Err(E_DAMAGED);
            for_each_in_order(
                archive,
                index,
                &|l| (*l == entry.locator).then_some(0),
                &|| ctl.is_cancelled(),
                &|| false,
                password,
                &mut |_, r| {
                    result = write_entry(r, entry, archive, dst, ctl, counters);
                    Ok(false)
                },
            )?;
            if ctl.is_cancelled() {
                return Err(E_ABORTED);
            }
            result
        }
        Locator::Rar(i) => super::rar_extract::extract_member(
            index, i, entry, archive, dst, ctl, counters, zips, password,
        ),
        Locator::Unsupported => Err(E_UNSUPPORTED),
        Locator::NeedsVolume => Err(super::E_VOLUME_MISSING),
        Locator::Missing | Locator::Folder => Err(E_DAMAGED),
    };
    // RAR checks its password apart from the data: its damage is damage.
    let maybe_password = entry.encrypted && index.format != Format::Rar;
    result.map_err(|hr| damage_or_password(hr, maybe_password))
}

/// Damaged data of an encrypted entry may be a wrong password: ZipCrypto's check passes one
/// wrong password in 256, and 7z cannot tell the two apart.
fn damage_or_password(hr: i32, encrypted: bool) -> i32 {
    match hr {
        E_DAMAGED if encrypted => super::E_WRONG_PASSWORD_OR_DAMAGED,
        other => other,
    }
}

/// Entry `i` of a zip, decrypted with `password` if it is encrypted.
fn open_zip<'a, R: Read + Seek>(
    za: &'a mut zip::ZipArchive<R>,
    i: usize,
    password: Option<&super::Password>,
) -> Result<zip::read::ZipFile<'a, R>, i32> {
    // From the catalogue: no seek, no read.
    let (encrypted, flags) = {
        let e = za.by_index_data(i).map_err(|e| map_zip_err(&e))?;
        (e.encrypted(), e.flags().as_u16())
    };
    if flags & super::zip_reader::STRONG_ENCRYPTION != 0 {
        return Err(E_ENCRYPTED);
    }
    match (encrypted, password) {
        (false, _) => za.by_index(i).map_err(|e| map_zip_err(&e)),
        (true, None) => Err(super::E_PASSWORD_REQUIRED),
        (true, Some(p)) => open_zip_trying(za, i, &super::zip_passwords(p)),
    }
}

/// Entry `i` decrypted with the first of `candidates` that its check takes.
fn open_zip_trying<'a, R: Read + Seek>(
    za: &'a mut zip::ZipArchive<R>,
    i: usize,
    candidates: &[Vec<u8>],
) -> Result<zip::read::ZipFile<'a, R>, i32> {
    let wrong = |e: zip::result::ZipError| match e {
        zip::result::ZipError::InvalidPassword => super::E_WRONG_PASSWORD,
        e => map_zip_err(&e),
    };
    let chosen = match candidates {
        [one] => one,
        _ => candidates
            .iter()
            .find(|c| za.by_index_decrypt(i, c).is_ok())
            .unwrap_or(&candidates[0]),
    };
    za.by_index_decrypt(i, chosen).map_err(wrong)
}

/// `E_CHANGED` when the archive file is no longer the one `index` was built from.
pub(crate) fn check_unchanged(index: &ArchiveIndex) -> Result<(), i32> {
    // A volume that is gone or different: the index no longer describes the archive.
    let same = index
        .stamp
        .iter()
        .all(|(path, stamp)| super::file_stamp(path).is_ok_and(|now| now == *stamp));
    if same { Ok(()) } else { Err(super::E_CHANGED) }
}

/// HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND): no such entry in the archive.
const E_NOT_FOUND: i32 = 0x8007_0002_u32 as i32;

/// Refuses entries that are never written: folders and links. Encrypted data is up to the
/// password.
fn check_extractable(entry: &IndexEntry) -> Result<(), i32> {
    if matches!(entry.link.as_deref(), Some(LinkKind::Symlink(_))) {
        return Err(E_LINK_NOT_COPIED);
    }
    if entry.entry.is_dir() || entry.locator == Locator::Missing {
        return Err(E_DAMAGED);
    }
    Ok(())
}

fn map_zip_err(e: &zip::result::ZipError) -> i32 {
    match e {
        zip::result::ZipError::UnsupportedArchive(msg) if msg.contains("ncrypt") => E_ENCRYPTED,
        zip::result::ZipError::UnsupportedArchive(_) => E_UNSUPPORTED,
        _ => E_DAMAGED,
    }
}

/// `path` as a string for std file APIs, with the `\\?\` prefix (long paths, streams).
fn os_path(path: &WPath) -> String {
    let wide = path.to_extended();
    String::from_utf16_lossy(&wide[..wide.len().saturating_sub(1)])
}

/// One pass over a 7z archive. Blocks without a wanted entry are skipped, and the pass
/// stops after the last wanted entry or when `stop` says so.
fn for_each_7z(
    archive: &WPath,
    password: Option<&super::Password>,
    wanted: &dyn Fn(&Locator) -> Option<usize>,
    stop: &dyn Fn() -> bool,
    f: &mut dyn FnMut(usize, &mut dyn Read) -> Result<bool, i32>,
) -> Result<(), i32> {
    use sevenz_rust2::EntryDecision;
    let file = super::open_pass(archive).map_err(|e| io_hr(&e))?;
    #[cfg(test)]
    STREAM_OPENS.with(|n| n.set(n.get() + 1));
    let mut reader = sevenz_rust2::ArchiveReader::new(file, sevenz_reader::password_of(password))
        .map_err(|e| sevenz_reader::map_err(&e, password))?;
    let (items, encrypted, block_of, base) = {
        let a = reader.archive();
        let items: Vec<Option<usize>> = (0..a.files.len())
            .map(|i| wanted(&Locator::SevenZ(i)))
            .collect();
        (
            items,
            (0..a.files.len())
                .map(|i| a.is_file_encrypted(i))
                .collect::<Vec<_>>(),
            a.stream_map.file_block_index.clone(),
            a.files.as_ptr() as usize,
        )
    };
    let mut block_wanted = vec![false; block_of.iter().flatten().max().map_or(0, |m| m + 1)];
    for (i, item) in items.iter().enumerate() {
        if let (Some(_), Some(Some(b))) = (item, block_of.get(i)) {
            block_wanted[*b] = true;
        }
    }
    let mut remaining = items.iter().flatten().count();
    let entry_size = std::mem::size_of::<sevenz_rust2::ArchiveEntry>();
    let mut failure = None;
    reader
        .for_each_entries_with_decision(|e, r| {
            #[cfg(test)]
            ENTRIES_SEEN.with(|n| n.set(n.get() + 1));
            if remaining == 0 || stop() {
                return Ok(EntryDecision::Stop);
            }
            // The decoder hands out references into `archive().files`: the offset is the index.
            let index = (e as *const sevenz_rust2::ArchiveEntry as usize)
                .checked_sub(base)
                .map(|off| off / entry_size)
                .filter(|&i| i < items.len());
            let Some(i) = index else {
                return Ok(EntryDecision::Continue);
            };
            let Some(item) = items[i] else {
                let block = block_of.get(i).copied().flatten();
                if block.is_none_or(|b| !block_wanted[b]) {
                    return Ok(EntryDecision::SkipBlock);
                }
                // A solid block: what comes before a wanted entry must be decoded.
                return Ok(if drain(r, stop) {
                    EntryDecision::Continue
                } else {
                    EntryDecision::Stop
                });
            };
            remaining -= 1;
            // The decoder of an encrypted block cannot tell a wrong password from damage: a
            // read that fails says both, so that the job asks for the password.
            let mut guarded = PasswordOrDamage(r, encrypted[i] && password.is_some());
            match f(item, &mut guarded) {
                Ok(true) if remaining > 0 => Ok(EntryDecision::Continue),
                Ok(_) => Ok(EntryDecision::Stop),
                Err(hr) => {
                    failure = Some(damage_or_password(hr, encrypted[i]));
                    Ok(EntryDecision::Stop)
                }
            }
        })
        .map_err(|e| sevenz_reader::map_err(&e, password))?;
    failure.map_or(Ok(()), Err)
}

/// The data of an entry: read errors, if `.1`, carry `E_WRONG_PASSWORD_OR_DAMAGED` instead
/// of being damage.
struct PasswordOrDamage<R>(R, bool);

impl<R: Read> Read for PasswordOrDamage<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf).map_err(|e| {
            if self.1 && is_damage(&e) {
                std::io::Error::other(ArchiveHr(super::E_WRONG_PASSWORD_OR_DAMAGED))
            } else {
                e
            }
        })
    }
}

/// Reads `r` to its end in chunks, giving up when `stop` says so; true when it got there.
fn drain(r: &mut dyn Read, stop: &dyn Fn() -> bool) -> bool {
    let mut buf = ChunkBuf::take();
    loop {
        if stop() {
            return false;
        }
        match r.read(&mut buf) {
            Ok(0) => return true,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return true, // the decoder reports the damage itself
        }
    }
}

/// Writes the data of `entry` from `src` to `dst` (which must not exist): at most the
/// declared size (more means a damaged or hostile archive), then the entry's date and
/// attributes and `archive`'s Mark of the Web.
pub fn write_entry(
    src: &mut dyn Read,
    entry: &IndexEntry,
    archive: &WPath,
    dst: &WPath,
    ctl: &Control,
    counters: &Counters,
) -> Result<(), i32> {
    if ctl.is_cancelled() {
        return Err(E_ABORTED);
    }
    let size = entry.entry.size;
    counters.file_total.store(size, Ordering::Relaxed);
    counters.file_done.store(0, Ordering::Relaxed);
    let dst_str = os_path(dst);
    // create_new: a target that exists is never touched (conflicts are resolved first).
    let out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&dst_str)
        .map_err(|e| io_hr(&e))?;
    // From here until it is complete the file is ours to remove: on an error and on a
    // panic in the decoder alike, nothing truncated stays under the final name.
    let mut partial = PartialFile {
        path: Some(&dst_str),
        counters,
    };
    let flush = ctl.flush_files.load(Ordering::Relaxed);
    let result = stream(src, out, size, ctl, counters)
        .and_then(|out| finish(out, entry, archive, &dst_str, flush));
    if result.is_ok() {
        partial.path = None;
    }
    result
}

/// A target file being written: removed when dropped still armed, with its bytes taken
/// back out of the progress.
struct PartialFile<'a> {
    path: Option<&'a str>,
    counters: &'a Counters,
}

impl Drop for PartialFile<'_> {
    fn drop(&mut self) {
        if let Some(p) = self.path.take() {
            let done = self.counters.file_done.swap(0, Ordering::Relaxed);
            self.counters.bytes_done.fetch_sub(done, Ordering::Relaxed);
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Copies exactly `size` bytes from `src` into `out` in chunks, honouring pause and cancel.
fn stream(
    src: &mut dyn Read,
    mut out: std::fs::File,
    size: u64,
    ctl: &Control,
    counters: &Counters,
) -> Result<std::fs::File, i32> {
    let mut buf = ChunkBuf::take();
    let mut written = 0u64;
    loop {
        if !ctl.wait_if_paused() || ctl.is_cancelled() {
            return Err(E_ABORTED);
        }
        let n = match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(carried_hr(&e).unwrap_or(E_DAMAGED)),
        };
        // More data than declared: a damaged or hostile archive (bomb).
        if written + n as u64 > size {
            return Err(E_DAMAGED);
        }
        out.write_all(&buf[..n]).map_err(|e| io_hr(&e))?;
        written += n as u64;
        counters.file_done.fetch_add(n as u64, Ordering::Relaxed);
        counters.bytes_done.fetch_add(n as u64, Ordering::Relaxed);
    }
    if written != size {
        return Err(E_DAMAGED);
    }
    Ok(out)
}

/// Date, Mark of the Web (where the volume can hold it) and attributes, in an order that leaves a read-only file
/// writable until its last step.
fn finish(
    out: std::fs::File,
    entry: &IndexEntry,
    archive: &WPath,
    dst: &str,
    flush: bool,
) -> Result<(), i32> {
    if let Some(mtime) = filetime_to_system(entry.entry.mtime) {
        out.set_modified(mtime).map_err(|e| io_hr(&e))?;
    }
    // A flush for every file is what extracting many small ones spent its time on. It is
    // kept where the entry is deleted from the archive next (`Control::flush_files`).
    if flush {
        out.sync_data().ok();
        #[cfg(test)]
        FLUSHED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(dst.to_string());
    }
    drop(out);
    if let Ok(zone) = std::fs::read(format!("{}:Zone.Identifier", os_path(archive))) {
        let stream = format!("{dst}:Zone.Identifier");
        #[cfg(test)]
        let stream = if FAIL_MOTW.with(std::cell::Cell::get) {
            format!("{dst}\\not-a-folder:Zone.Identifier")
        } else {
            stream
        };
        // Best effort, as in Explorer: volumes without streams (FAT32, exFAT, some shares)
        // cannot hold it, and failing every file there would make extraction useless. A
        // caller that opens or runs the file checks with `mark_of_the_web`.
        let _ = std::fs::write(stream, zone);
    }
    let keep = entry.entry.attrs & (ATTR_READONLY | ATTR_HIDDEN | ATTR_SYSTEM);
    if keep != 0 {
        set_attributes(dst, keep)?;
    }
    Ok(())
}

/// Whether a file extracted from an archive carries the archive's Mark of the Web.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkOfTheWeb {
    /// The archive has no mark, so the file needs none.
    NotNeeded,
    /// The file has the archive's mark.
    Copied,
    /// The archive has a mark and the file does not have it: writing it failed (a volume
    /// without streams, say). Opening or running the file would skip the checks the mark
    /// asks for (SmartScreen, Office's Protected View).
    Missing,
}

/// Checks the Mark of the Web of `file`, extracted from `archive`. Extraction writes the
/// mark as best it can and goes on without it (a copy to a FAT stick must not fail on
/// every file); a caller about to open or run the file asks here first.
pub fn mark_of_the_web(archive: &WPath, file: &WPath) -> MarkOfTheWeb {
    let stream = |p: &WPath| format!("{}:Zone.Identifier", os_path(p));
    let Ok(zone) = std::fs::read(stream(archive)) else {
        return MarkOfTheWeb::NotNeeded;
    };
    match std::fs::read(stream(file)) {
        Ok(mark) if mark == zone => MarkOfTheWeb::Copied,
        _ => MarkOfTheWeb::Missing,
    }
}

/// The time of an entry's FILETIME; None for 0 (unknown) and for values a file cannot
/// carry (past the largest valid FILETIME): the date comes from the archive, and a
/// hostile one must neither overflow nor fail the extraction.
fn filetime_to_system(ft: u64) -> Option<std::time::SystemTime> {
    const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;
    if ft == 0 || ft > i64::MAX as u64 {
        return None;
    }
    let unix = std::time::UNIX_EPOCH;
    let span = |t: u64| std::time::Duration::new(t / 10_000_000, (t % 10_000_000) as u32 * 100);
    if ft >= EPOCH_DIFF_100NS {
        unix.checked_add(span(ft - EPOCH_DIFF_100NS))
    } else {
        unix.checked_sub(span(EPOCH_DIFF_100NS - ft))
    }
}

#[cfg(windows)]
fn set_attributes(path: &str, attrs: u32) -> Result<(), i32> {
    use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW};
    use windows::core::PCWSTR;
    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    // SAFETY: wide is NUL-terminated and outlives the call.
    unsafe { SetFileAttributesW(PCWSTR(wide.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(attrs)) }
        .map_err(|e| e.code().0)
}

#[cfg(not(windows))]
fn set_attributes(_: &str, _: u32) -> Result<(), i32> {
    Ok(())
}

/// Sets a file's attributes (tests of other modules).
#[cfg(test)]
pub(crate) fn tests_set_attributes(path: &std::path::Path, attrs: u32) {
    set_attributes(&path.to_string_lossy(), attrs).unwrap();
}

/// One pass over the archive in its stored order, for formats that can only be read
/// front to back (compressed tar, solid 7z). `wanted` picks the entries to hand to `f`
/// (by locator); `f` gets the item number and the entry's data, and returns false to stop.
/// A panic in a decoder ends the pass as damage (`E_DAMAGED`).
pub fn for_each_in_order(
    archive: &WPath,
    index: &ArchiveIndex,
    wanted: &dyn Fn(&Locator) -> Option<usize>,
    stop: &dyn Fn() -> bool,
    pause: &dyn Fn() -> bool,
    password: Option<&super::Password>,
    f: &mut dyn FnMut(usize, &mut dyn Read) -> Result<bool, i32>,
) -> Result<(), i32> {
    super::guarded(|| pass_unguarded(archive, index, wanted, stop, pause, password, f))
}

fn pass_unguarded(
    archive: &WPath,
    index: &ArchiveIndex,
    wanted: &dyn Fn(&Locator) -> Option<usize>,
    stop: &dyn Fn() -> bool,
    pause: &dyn Fn() -> bool,
    password: Option<&super::Password>,
    f: &mut dyn FnMut(usize, &mut dyn Read) -> Result<bool, i32>,
) -> Result<(), i32> {
    check_unchanged(index)?;
    match index.format {
        Format::Rar => {
            // Its own set for this pass, closed when the pass ends; opening it stops with
            // the pass.
            let pool = ZipPool::default();
            let set = pool.rar_set(archive, password, stop)?;
            super::rar_extract::rar_pass(
                &set,
                index.solid,
                &|k| wanted(&Locator::Rar(k)),
                stop,
                pause,
                password,
                f,
            )
        }
        Format::SevenZ => for_each_7z(archive, password, wanted, stop, f),
        Format::Zip => {
            let file = super::open_pass(archive).map_err(|e| io_hr(&e))?;
            let mut za = zip::ZipArchive::new(file).map_err(|_| E_DAMAGED)?;
            for i in 0..za.len() {
                if stop() {
                    break;
                }
                let Some(item) = wanted(&Locator::Zip(i)) else {
                    continue;
                };
                let entry = open_zip(&mut za, i, password)?;
                let encrypted = entry.encrypted();
                let mut entry = PasswordOrDamage(entry, encrypted);
                let go_on = f(item, &mut entry).map_err(|hr| damage_or_password(hr, encrypted))?;
                if !go_on {
                    break;
                }
            }
            Ok(())
        }
        _ => {
            let mut remaining = index.wanted_count(wanted);
            if remaining == 0 {
                return Ok(());
            }
            #[cfg(test)]
            STREAM_OPENS.with(|n| n.set(n.get() + 1));
            let mut tar = tar::Archive::new(tar_reader::open_stream(archive, index.format)?);
            for (ordinal, e) in tar.entries().map_err(|_| E_DAMAGED)?.enumerate() {
                if stop() {
                    break;
                }
                #[cfg(test)]
                ENTRIES_SEEN.with(|n| n.set(n.get() + 1));
                let mut e = e.map_err(|_| E_DAMAGED)?;
                let locator = tar_reader::locator(ordinal, &e);
                match wanted(&locator) {
                    Some(item) => {
                        remaining -= 1;
                        if !f(item, &mut e)? || remaining == 0 {
                            break;
                        }
                    }
                    // Skip the data here, in chunks, so Cancel is seen inside large entries.
                    None => {
                        if !drain(&mut e, stop) {
                            break;
                        }
                    }
                }
            }
            Ok(())
        }
    }
}

/// Ok when `needed` bytes fit on the volume of `target_dir` (or its nearest existing
/// parent); otherwise the bytes available.
pub fn free_space_ok(target_dir: &WPath, needed: u64) -> Result<(), u64> {
    let mut dir = target_dir.clone();
    while !std::path::Path::new(&os_path(&dir)).is_dir() {
        match dir.parent() {
            Some((parent, _)) => dir = parent,
            None => return Ok(()), // nothing to measure: let the copy report the error
        }
    }
    let avail = available_bytes(&dir).unwrap_or(u64::MAX);
    if needed <= avail { Ok(()) } else { Err(avail) }
}

#[cfg(windows)]
fn available_bytes(dir: &WPath) -> Option<u64> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::PCWSTR;
    let mut wide = dir.to_extended();
    // GetDiskFreeSpaceExW wants a folder path ending in a backslash.
    if wide.len() >= 2 && wide[wide.len() - 2] != u16::from(b'\\') {
        wide.insert(wide.len() - 1, u16::from(b'\\'));
    }
    let mut avail = 0u64;
    // SAFETY: wide is NUL-terminated; the out pointer is a valid u64.
    unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut avail), None, None) }.ok()?;
    Some(avail)
}

#[cfg(not(windows))]
fn available_bytes(_: &WPath) -> Option<u64> {
    None
}

#[cfg(test)]
thread_local! {
    /// Decoders opened by this thread (each pass runs on the caller's thread).
    static STREAM_OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Zip central directories parsed for single extractions.
    static ZIP_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Entries a one-pass read has looked at (wanted or not).
    static ENTRIES_SEEN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Makes the Mark of the Web write fail, as on a volume without streams.
    static FAIL_MOTW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Targets flushed to the disk by `finish`, for tests of any thread to look their own up.
#[cfg(test)]
pub(crate) static FLUSHED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Whether `finish` flushed the file at `dst` (a path as `Path::display` gives it).
#[cfg(test)]
pub(crate) fn was_flushed(dst: &std::path::Path) -> bool {
    let want = dst.to_string_lossy().to_uppercase();
    FLUSHED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .any(|p| p.to_uppercase().trim_start_matches(r"\\?\") == want)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::index::tests::{TempDir, make_zip, tar_tree, w, wpath};
    use crate::archive::{E_DAMAGED, build_index};
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn index_of(p: &std::path::Path) -> ArchiveIndex {
        build_index(&wpath(p), None, &AtomicBool::new(false)).unwrap()
    }

    fn extract(p: &std::path::Path, inner: &str, dst: &std::path::Path) -> Result<(), i32> {
        let ix = index_of(p);
        extract_entry(
            &wpath(p),
            &ix,
            &w(inner),
            &wpath(dst),
            &Control::default(),
            &Counters::default(),
        )
    }

    fn mtime_of(p: &std::path::Path) -> u64 {
        let t = std::fs::metadata(p).unwrap().modified().unwrap();
        let d = t.duration_since(std::time::UNIX_EPOCH).unwrap();
        crate::archive::unix_to_filetime(d.as_secs() as i64) + u64::from(d.subsec_nanos() / 100)
    }

    fn attrs_of(p: &std::path::Path) -> u32 {
        use std::os::windows::fs::MetadataExt;
        std::fs::metadata(p).unwrap().file_attributes()
    }

    #[test]
    fn extracts_from_each_format() {
        let t = TempDir::new("x-formats");
        let zp = t.file("t.zip");
        make_zip(&zp);
        let tp = t.file("t.tar");
        std::fs::write(&tp, tar_tree()).unwrap();
        let gp = t.file("t.tgz");
        {
            let mut e = flate2::write::GzEncoder::new(
                std::fs::File::create(&gp).unwrap(),
                flate2::Compression::default(),
            );
            e.write_all(&tar_tree()).unwrap();
            e.finish().unwrap();
        }
        let sp = t.file("t.7z");
        crate::archive::index::tests::make_7z(&sp);
        for (i, p) in [&zp, &tp, &gp, &sp].into_iter().enumerate() {
            let dst = t.file(&format!("c{i}.txt"));
            extract(p, "a\\b\\c.txt", &dst).unwrap();
            assert_eq!(std::fs::read(&dst).unwrap(), b"hello c", "{p:?}");
        }
    }

    /// A plain tar holding a GNU sparse file (`holes.bin`: 512 × 'a', a 3 KiB hole, 512 ×
    /// 'b'; 1 KiB stored) and then `after.txt`. The tar crate cannot write sparse entries,
    /// so the header is made by hand.
    fn sparse_tar() -> (Vec<u8>, Vec<u8>) {
        let mut h = tar::Header::new_gnu();
        h.set_path("holes.bin").unwrap();
        h.set_entry_type(tar::EntryType::GNUSparse);
        h.set_mode(0o644);
        h.set_size(1024);
        {
            let g = h.as_gnu_mut().unwrap();
            g.sparse[0].set_offset(0);
            g.sparse[0].set_length(512);
            g.sparse[1].set_offset(3584);
            g.sparse[1].set_length(512);
            g.set_real_size(4096);
        }
        h.set_cksum();
        let mut tar = h.as_bytes().to_vec();
        tar.extend(std::iter::repeat_n(b'a', 512));
        tar.extend(std::iter::repeat_n(b'b', 512));
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_ustar();
        h.set_size(5);
        h.set_cksum();
        b.append_data(&mut h, "after.txt", &b"after"[..]).unwrap();
        tar.extend(b.into_inner().unwrap());
        let mut expanded = vec![b'a'; 512];
        expanded.extend(vec![0u8; 3072]);
        expanded.extend(vec![b'b'; 512]);
        (tar, expanded)
    }

    /// Gives `good` bytes, then panics: a decoder bug part way through an entry.
    struct PanicsPartWay {
        good: usize,
    }

    impl Read for PanicsPartWay {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.good == 0 {
                panic!("a decoder bug");
            }
            let n = self.good.min(buf.len());
            buf[..n].fill(b'x');
            self.good -= n;
            Ok(n)
        }
    }

    #[test]
    fn a_panic_while_writing_leaves_no_partial_file() {
        let t = TempDir::new("x-panic-write");
        let zp = t.file("t.zip");
        make_zip(&zp);
        let ix = index_of(&zp);
        let mut entry = ix.get(&w("d.txt")).unwrap().clone();
        entry.entry.size = 1 << 20;
        let dst = t.file("half.bin");
        let counters = Counters::default();
        let hit = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            write_entry(
                &mut PanicsPartWay { good: 1000 },
                &entry,
                &wpath(&zp),
                &wpath(&dst),
                &Control::default(),
                &counters,
            )
        }));
        assert!(hit.is_err());
        assert!(!dst.exists(), "no truncated file under the final name");
        assert_eq!(counters.bytes_done.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_panic_in_a_pass_is_an_error() {
        let t = TempDir::new("x-panic-pass");
        let gp = t.file("t.tgz");
        {
            let mut e = flate2::write::GzEncoder::new(
                std::fs::File::create(&gp).unwrap(),
                flate2::Compression::default(),
            );
            e.write_all(&tar_tree()).unwrap();
            e.finish().unwrap();
        }
        let ix = index_of(&gp);
        let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for_each_in_order(
                &wpath(&gp),
                &ix,
                &|_| Some(0),
                &|| false,
                &|| false,
                None,
                &mut |_, _| panic!("a decoder bug"),
            )
        }));
        assert_eq!(got.ok(), Some(Err(E_DAMAGED)));
    }

    #[test]
    fn sparse_file_in_a_plain_tar_extracts_expanded() {
        let t = TempDir::new("x-sparse");
        let (tar, expanded) = sparse_tar();
        let p = t.file("s.tar");
        std::fs::write(&p, &tar).unwrap();
        let ix = index_of(&p);
        assert_eq!(ix.get(&w("holes.bin")).unwrap().entry.size, 4096);
        let dst = t.file("holes.bin");
        extract(&p, "holes.bin", &dst).unwrap();
        assert!(std::fs::read(&dst).unwrap() == expanded, "holes in place");
        let dst = t.file("after.txt");
        extract(&p, "after.txt", &dst).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"after");
    }

    #[test]
    fn extracts_entry_with_metadata() {
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
        let t = TempDir::new("x-meta");
        let p = t.file("m.7z");
        let mut e = ArchiveEntry::new_file("h.txt");
        e.has_windows_attributes = true;
        e.windows_attributes = 0x2 | 0x20; // hidden, archive
        e.has_last_modified_date = true;
        e.last_modified_date = 133_000_000_000_000_000u64.into();
        let mut wr = ArchiveWriter::create(&p).unwrap();
        wr.push_archive_entry(e, Some(&b"meta"[..])).unwrap();
        wr.finish().unwrap();
        let dst = t.file("h.txt");
        extract(&p, "h.txt", &dst).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"meta");
        assert!(attrs_of(&dst) & 0x2 != 0, "hidden kept");
        assert_eq!(mtime_of(&dst), 133_000_000_000_000_000);
    }

    #[test]
    fn forged_declared_size_stops() {
        let t = TempDir::new("x-forged");
        let zp = t.file("t.zip");
        make_zip(&zp);
        let ix = index_of(&zp);
        let mut entry = ix.get(&w("d.txt")).unwrap().clone();
        entry.entry.size = 10;
        let dst = t.file("big.bin");
        let counters = Counters::default();
        let mut src = std::io::Cursor::new(vec![7u8; 1 << 20]);
        let r = write_entry(
            &mut src,
            &entry,
            &wpath(&zp),
            &wpath(&dst),
            &Control::default(),
            &counters,
        );
        assert_eq!(r, Err(E_DAMAGED));
        assert!(!dst.exists());
        assert_eq!(counters.bytes_done.load(Ordering::Relaxed), 0);
        // A stream shorter than declared is damaged too.
        let mut short = std::io::Cursor::new(vec![1u8; 3]);
        let r = write_entry(
            &mut short,
            &entry,
            &wpath(&zp),
            &wpath(&dst),
            &Control::default(),
            &counters,
        );
        assert_eq!(r, Err(E_DAMAGED));
        assert!(!dst.exists());
    }

    #[test]
    fn a_hostile_date_extracts_without_one() {
        let t = TempDir::new("x-hostile-date");
        let zp = t.file("t.zip");
        make_zip(&zp);
        let ix = index_of(&zp);
        for mtime in [u64::MAX, i64::MAX as u64 + 1, 0x7FFF_FFFF_FFFF_FFFF] {
            let mut entry = ix.get(&w("d.txt")).unwrap().clone();
            entry.entry.mtime = mtime;
            let dst = t.file(&format!("{mtime}.txt"));
            let r = write_entry(
                &mut std::io::Cursor::new(b"dd".to_vec()),
                &entry,
                &wpath(&zp),
                &wpath(&dst),
                &Control::default(),
                &Counters::default(),
            );
            assert_eq!(r, Ok(()), "{mtime:#x}");
            assert_eq!(std::fs::read(&dst).unwrap(), b"dd");
        }
    }

    #[test]
    fn pause_then_resume_completes() {
        let t = TempDir::new("x-pause");
        let zp = t.file("t.zip");
        make_zip(&zp);
        let ix = index_of(&zp);
        let mut entry = ix.get(&w("d.txt")).unwrap().clone();
        entry.entry.size = 3 * CHUNK as u64;
        let dst = t.file("p.bin");
        let ctl = Control::default();
        let counters = Counters::default();
        ctl.pause();
        std::thread::scope(|s| {
            let h = s.spawn(|| {
                let mut src = std::io::Cursor::new(vec![9u8; 3 * CHUNK]);
                write_entry(&mut src, &entry, &wpath(&zp), &wpath(&dst), &ctl, &counters)
            });
            std::thread::sleep(std::time::Duration::from_millis(300));
            assert_eq!(counters.bytes_done.load(Ordering::Relaxed), 0);
            assert!(!h.is_finished());
            ctl.resume();
            assert_eq!(h.join().unwrap(), Ok(()));
        });
        assert_eq!(std::fs::metadata(&dst).unwrap().len(), 3 * CHUNK as u64);
        assert_eq!(
            counters.bytes_done.load(Ordering::Relaxed),
            3 * CHUNK as u64
        );
    }

    #[test]
    fn cancel_leaves_no_file() {
        let t = TempDir::new("x-cancel");
        let zp = t.file("t.zip");
        make_zip(&zp);
        let ix = index_of(&zp);
        let mut entry = ix.get(&w("d.txt")).unwrap().clone();
        entry.entry.size = 3 * CHUNK as u64;
        let dst = t.file("c.bin");
        let ctl = Control::default();
        ctl.cancel();
        let counters = Counters::default();
        let mut src = std::io::Cursor::new(vec![9u8; 3 * CHUNK]);
        let r = write_entry(&mut src, &entry, &wpath(&zp), &wpath(&dst), &ctl, &counters);
        assert_eq!(r, Err(crate::copy::file::E_ABORTED));
        assert!(!dst.exists());
        assert_eq!(counters.bytes_done.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn existing_target_is_refused_and_kept() {
        let t = TempDir::new("x-exists");
        let zp = t.file("t.zip");
        make_zip(&zp);
        let dst = t.file("d.txt");
        std::fs::write(&dst, "mine").unwrap();
        assert!(extract(&zp, "d.txt", &dst).is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), b"mine");
    }

    #[test]
    fn motw_copied_from_archive() {
        let t = TempDir::new("x-motw");
        let zp = t.file("dl.zip");
        make_zip(&zp);
        let zone = "[ZoneTransfer]\r\nZoneId=3\r\n";
        std::fs::write(format!("{}:Zone.Identifier", zp.display()), zone).unwrap();
        let dst = t.file("d.txt");
        extract(&zp, "d.txt", &dst).unwrap();
        let got = std::fs::read_to_string(format!("{}:Zone.Identifier", dst.display())).unwrap();
        assert_eq!(got, zone);
        // No MotW on the archive: none on the file.
        let plain = t.file("plain.zip");
        make_zip(&plain);
        let dst2 = t.file("d2.txt");
        extract(&plain, "d.txt", &dst2).unwrap();
        assert!(std::fs::read(format!("{}:Zone.Identifier", dst2.display())).is_err());
    }

    #[test]
    fn a_file_is_flushed_only_when_the_job_asks() {
        let t = TempDir::new("x-flush");
        let zp = t.file("a.zip");
        make_zip(&zp);
        let index = index_of(&zp);
        let counters = Counters::default();
        let plain = t.file("plain.txt");
        let ctl = Control::default();
        extract_entry(
            &wpath(&zp),
            &index,
            &w("d.txt"),
            &wpath(&plain),
            &ctl,
            &counters,
        )
        .unwrap();
        assert!(
            !was_flushed(&plain),
            "left to the cache, like a copied file"
        );
        let kept = t.file("kept.txt");
        ctl.flush_files.store(true, Ordering::Relaxed);
        extract_entry(
            &wpath(&zp),
            &index,
            &w("d.txt"),
            &wpath(&kept),
            &ctl,
            &counters,
        )
        .unwrap();
        assert!(was_flushed(&kept));
        assert_eq!(std::fs::read(&kept).unwrap(), b"dd");
    }

    #[test]
    fn motw_write_failure_keeps_the_file() {
        // FAT32/exFAT sticks and some shares have no alternate data streams.
        let t = TempDir::new("x-motw-fat");
        let zp = t.file("dl.zip");
        make_zip(&zp);
        std::fs::write(
            format!("{}:Zone.Identifier", zp.display()),
            "[ZoneTransfer]\r\nZoneId=3\r\n",
        )
        .unwrap();
        let dst = t.file("d.txt");
        FAIL_MOTW.with(|f| f.set(true));
        let r = extract(&zp, "d.txt", &dst);
        FAIL_MOTW.with(|f| f.set(false));
        assert_eq!(r, Ok(()));
        assert_eq!(std::fs::read(&dst).unwrap(), b"dd");
    }

    #[test]
    fn a_missing_mark_of_the_web_can_be_told() {
        let t = TempDir::new("x-motw-check");
        let zp = t.file("dl.zip");
        make_zip(&zp);
        std::fs::write(
            format!("{}:Zone.Identifier", zp.display()),
            "[ZoneTransfer]\r\nZoneId=3\r\n",
        )
        .unwrap();
        let marked = t.file("marked.txt");
        extract(&zp, "d.txt", &marked).unwrap();
        assert_eq!(
            mark_of_the_web(&wpath(&zp), &wpath(&marked)),
            MarkOfTheWeb::Copied
        );
        let unmarked = t.file("unmarked.txt");
        FAIL_MOTW.with(|f| f.set(true));
        let r = extract(&zp, "d.txt", &unmarked);
        FAIL_MOTW.with(|f| f.set(false));
        assert_eq!(r, Ok(()), "a copy still extracts it");
        assert_eq!(
            mark_of_the_web(&wpath(&zp), &wpath(&unmarked)),
            MarkOfTheWeb::Missing,
            "but whoever runs it can tell"
        );
        let plain = t.file("plain.zip");
        make_zip(&plain);
        let from_plain = t.file("from_plain.txt");
        extract(&plain, "d.txt", &from_plain).unwrap();
        assert_eq!(
            mark_of_the_web(&wpath(&plain), &wpath(&from_plain)),
            MarkOfTheWeb::NotNeeded
        );
    }

    #[test]
    fn sequential_extracts_tar_gz_in_one_pass() {
        let t = TempDir::new("x-seq");
        let mut b = tar::Builder::new(Vec::new());
        for i in 0..5 {
            let data = format!("file {i}");
            let mut h = tar::Header::new_ustar();
            h.set_size(data.len() as u64);
            h.set_cksum();
            b.append_data(&mut h, format!("f{i}.txt"), data.as_bytes())
                .unwrap();
        }
        let gp = t.file("s.tar.gz");
        {
            let mut e = flate2::write::GzEncoder::new(
                std::fs::File::create(&gp).unwrap(),
                flate2::Compression::default(),
            );
            e.write_all(&b.into_inner().unwrap()).unwrap();
            e.finish().unwrap();
        }
        let ix = index_of(&gp);
        let pick: Vec<Locator> = ["f1.txt", "f3.txt", "f4.txt"]
            .iter()
            .map(|n| ix.get(&w(n)).unwrap().locator)
            .collect();
        let before = STREAM_OPENS.with(|n| n.get());
        let mut got = Vec::new();
        for_each_in_order(
            &wpath(&gp),
            &ix,
            &|l| pick.iter().position(|p| p == l),
            &|| false,
            &|| false,
            None,
            &mut |item, r| {
                let mut s = String::new();
                r.read_to_string(&mut s).unwrap();
                got.push((item, s));
                Ok(true)
            },
        )
        .unwrap();
        let opens = STREAM_OPENS.with(|n| n.get()) - before;
        assert_eq!(opens, 1, "one decoder for the whole pass");
        assert_eq!(
            got,
            [
                (0, "file 1".to_string()),
                (1, "file 3".to_string()),
                (2, "file 4".to_string())
            ]
        );
    }

    fn tgz_of(t: &TempDir, n: usize) -> std::path::PathBuf {
        let mut b = tar::Builder::new(Vec::new());
        for i in 0..n {
            let data = format!("file {i}");
            let mut h = tar::Header::new_ustar();
            h.set_size(data.len() as u64);
            h.set_cksum();
            b.append_data(&mut h, format!("f{i}.txt"), data.as_bytes())
                .unwrap();
        }
        let gp = t.file("n.tar.gz");
        let mut e = flate2::write::GzEncoder::new(
            std::fs::File::create(&gp).unwrap(),
            flate2::Compression::default(),
        );
        e.write_all(&b.into_inner().unwrap()).unwrap();
        e.finish().unwrap();
        gp
    }

    fn seen() -> usize {
        ENTRIES_SEEN.with(std::cell::Cell::get)
    }

    #[test]
    fn one_pass_tar_stops_after_last_wanted() {
        let t = TempDir::new("x-stop-tar");
        let gp = tgz_of(&t, 6);
        let ix = index_of(&gp);
        let want = ix.get(&w("f1.txt")).unwrap().locator;
        let before = seen();
        let mut got = 0;
        for_each_in_order(
            &wpath(&gp),
            &ix,
            &|l| (*l == want).then_some(0),
            &|| false,
            &|| false,
            None,
            &mut |_, _| {
                got += 1;
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(got, 1);
        assert_eq!(seen() - before, 2, "f0, f1, then stop");
    }

    #[test]
    fn one_pass_7z_stops_after_last_wanted() {
        // make_7z writes one block per file, so later blocks need not be decoded.
        let t = TempDir::new("x-stop-7z");
        let sp = t.file("t.7z");
        crate::archive::index::tests::make_7z(&sp);
        let ix = index_of(&sp);
        let want = ix.get(&w("a\\b\\c.txt")).unwrap().locator;
        let before = seen();
        let mut got = Vec::new();
        for_each_in_order(
            &wpath(&sp),
            &ix,
            &|l| (*l == want).then_some(0),
            &|| false,
            &|| false,
            None,
            &mut |_, r| {
                let mut v = Vec::new();
                r.read_to_end(&mut v).unwrap();
                got.push(v);
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(got, [b"hello c".to_vec()]);
        let looked = seen() - before;
        assert!(looked <= 2, "stopped after the wanted file ({looked} seen)");
    }

    #[test]
    fn one_pass_stops_when_cancelled() {
        let t = TempDir::new("x-stop-cancel");
        let gp = tgz_of(&t, 6);
        let ix = index_of(&gp);
        let want: Vec<Locator> = ["f1.txt", "f4.txt"]
            .iter()
            .map(|n| ix.get(&w(n)).unwrap().locator)
            .collect();
        let cancelled = std::cell::Cell::new(false);
        let before = seen();
        let mut got = Vec::new();
        for_each_in_order(
            &wpath(&gp),
            &ix,
            &|l| want.iter().position(|p| p == l),
            &|| cancelled.get(),
            &|| false,
            None,
            &mut |i, _| {
                got.push(i);
                cancelled.set(true); // the user presses Cancel during the first file
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(got, [0]);
        assert_eq!(seen() - before, 2, "no entry looked at after Cancel");
    }

    #[test]
    fn extract_entry_honours_cancel_in_streams() {
        let t = TempDir::new("x-cancel-walk");
        let gp = tgz_of(&t, 6);
        let ix = index_of(&gp);
        let ctl = Control::default();
        ctl.cancel();
        let dst = t.file("f5.txt");
        let before = seen();
        let r = extract_entry(
            &wpath(&gp),
            &ix,
            &w("f5.txt"),
            &wpath(&dst),
            &ctl,
            &Counters::default(),
        );
        assert_eq!(r, Err(crate::copy::file::E_ABORTED));
        assert_eq!(seen() - before, 0, "nothing decoded after Cancel");
        assert!(!dst.exists());
    }

    #[test]
    fn archive_replaced_after_indexing_is_refused() {
        // The index's positions belong to the archive as it was read; a replaced file
        // (a new build, or F5 of an inner a.zip over its own archive) must not be read
        // with them.
        let t = TempDir::new("x-changed");
        let zp = t.file("t.zip");
        make_zip(&zp);
        let ix = index_of(&zp);
        let gp = tgz_of(&t, 3);
        let gix = index_of(&gp);
        // Replace both files: other contents, another size.
        {
            let mut z = zip::ZipWriter::new(std::fs::File::create(&zp).unwrap());
            z.start_file("d.txt", zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(b"other contents").unwrap();
            z.finish().unwrap();
        }
        std::fs::write(
            &gp,
            std::fs::read(tgz_of(&TempDir::new("x-changed2"), 5)).unwrap(),
        )
        .unwrap();
        let dst = t.file("d.txt");
        let r = extract_entry(
            &wpath(&zp),
            &ix,
            &w("d.txt"),
            &wpath(&dst),
            &Control::default(),
            &Counters::default(),
        );
        assert_eq!(r, Err(crate::archive::E_CHANGED));
        assert!(!dst.exists());
        let r = for_each_in_order(
            &wpath(&gp),
            &gix,
            &|_| Some(0),
            &|| false,
            &|| false,
            None,
            &mut |_, _| panic!("must not read a replaced archive"),
        );
        assert_eq!(r, Err(crate::archive::E_CHANGED));
    }

    #[test]
    fn volume_replaced_after_indexing_is_refused() {
        let t = TempDir::new("x-vol-changed");
        for n in [
            "multivol.part1.rar",
            "multivol.part2.rar",
            "multivol.part3.rar",
        ] {
            std::fs::copy(crate::archive::tests::rar_fixture(n), t.file(n)).unwrap();
        }
        let ix = index_of(&t.file("multivol.part1.rar"));
        let f = std::fs::File::options()
            .write(true)
            .open(t.file("multivol.part3.rar"))
            .unwrap();
        f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(10))
            .unwrap();
        drop(f);
        let dst = t.file("out.bin");
        let r = extract_entry(
            &wpath(&t.file("multivol.part1.rar")),
            &ix,
            &w("random_4k.bin"),
            &wpath(&dst),
            &Control::default(),
            &Counters::default(),
        );
        assert_eq!(r, Err(crate::archive::E_CHANGED));
        assert!(!dst.exists());
    }

    #[test]
    fn a_pool_given_a_catalogue_does_not_parse_again() {
        let t = TempDir::new("x-pool-seed");
        let zp = t.file("a.zip");
        make_zip(&zp);
        let ix = index_of(&zp);
        let extract = |pool: &ZipPool, name: &str| {
            extract_entry_with(
                &wpath(&zp),
                &ix,
                &w(name),
                &wpath(&t.file(&format!(
                    "{}-{}",
                    pool.parses.load(Ordering::Relaxed),
                    name.replace('\\', "_")
                ))),
                &Control::default(),
                &Counters::default(),
                pool,
                None,
            )
            .unwrap();
        };
        let first = ZipPool::default();
        extract(&first, "d.txt");
        assert_eq!(first.parses.load(Ordering::Relaxed), 1);
        let catalogue = first.catalogue().expect("parsed");
        assert_eq!(catalogue.entries(), 3, "a/b/c.txt, d.txt, e/");
        let second = ZipPool::with_catalogue(Some(catalogue.clone()));
        extract(&second, "a\\b\\c.txt");
        assert_eq!(
            second.parses.load(Ordering::Relaxed),
            0,
            "given, not parsed"
        );
        assert!(second.catalogue().unwrap().same(&catalogue));
        assert!(ZipPool::with_catalogue(None).catalogue().is_none());
    }

    #[test]
    fn lanes_that_start_together_share_one_parsed_catalogue() {
        let t = TempDir::new("x-pool-lanes");
        let zp = t.file("many.zip");
        {
            let mut z = zip::ZipWriter::new(std::fs::File::create(&zp).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            for i in 0..64 {
                z.start_file(format!("f{i}.txt"), o).unwrap();
                z.write_all(format!("data of {i}").as_bytes()).unwrap();
            }
            z.finish().unwrap();
        }
        let ix = index_of(&zp);
        let pool = ZipPool::default();
        const LANES: usize = 8;
        // Every lane asks for a reader before any has given one back.
        let start = std::sync::Barrier::new(LANES);
        std::thread::scope(|s| {
            for lane in 0..LANES {
                let (pool, ix, zp, t, start) = (&pool, &ix, &zp, &t, &start);
                s.spawn(move || {
                    start.wait();
                    for i in (lane..64).step_by(LANES) {
                        extract_entry_with(
                            &wpath(zp),
                            ix,
                            &w(&format!("f{i}.txt")),
                            &wpath(&t.file(&format!("o{i}.txt"))),
                            &Control::default(),
                            &Counters::default(),
                            pool,
                            None,
                        )
                        .unwrap();
                    }
                });
            }
        });
        assert_eq!(
            pool.parses.load(Ordering::Relaxed),
            1,
            "one catalogue for all"
        );
        for i in 0..64 {
            assert_eq!(
                std::fs::read(t.file(&format!("o{i}.txt"))).unwrap(),
                format!("data of {i}").as_bytes()
            );
        }
    }

    #[test]
    fn zip_central_directory_parsed_once_per_pool() {
        let t = TempDir::new("x-pool");
        let zp = t.file("many.zip");
        {
            let mut z = zip::ZipWriter::new(std::fs::File::create(&zp).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            for i in 0..20 {
                z.start_file(format!("f{i}.txt"), o).unwrap();
                z.write_all(b"x").unwrap();
            }
            z.finish().unwrap();
        }
        let ix = index_of(&zp);
        let pool = ZipPool::default();
        let before = ZIP_PARSES.with(std::cell::Cell::get);
        for i in 0..20 {
            extract_entry_with(
                &wpath(&zp),
                &ix,
                &w(&format!("f{i}.txt")),
                &wpath(&t.file(&format!("o{i}.txt"))),
                &Control::default(),
                &Counters::default(),
                &pool,
                None,
            )
            .unwrap();
        }
        assert_eq!(ZIP_PARSES.with(std::cell::Cell::get) - before, 1);
    }

    #[test]
    fn sequential_7z_in_one_pass() {
        let t = TempDir::new("x-seq7");
        let sp = t.file("t.7z");
        crate::archive::index::tests::make_7z(&sp);
        let ix = index_of(&sp);
        let want = [
            ix.get(&w("a\\b\\c.txt")).unwrap().locator,
            ix.get(&w("d.txt")).unwrap().locator,
        ];
        let mut got = Vec::new();
        for_each_in_order(
            &wpath(&sp),
            &ix,
            &|l| want.iter().position(|p| p == l),
            &|| false,
            &|| false,
            None,
            &mut |i, r| {
                let mut v = Vec::new();
                r.read_to_end(&mut v).unwrap();
                got.push((i, v));
                Ok(true)
            },
        )
        .unwrap();
        got.sort();
        assert_eq!(got, [(0, b"hello c".to_vec()), (1, b"dd".to_vec())]);
    }

    #[test]
    fn free_space_check() {
        let tmp = wpath(&std::env::temp_dir());
        assert!(free_space_ok(&tmp, 1).is_ok());
        let avail = free_space_ok(&tmp, u64::MAX).unwrap_err();
        assert!(avail > 0 && avail < u64::MAX);
        // A folder that does not exist yet: its nearest existing parent counts.
        let missing = wpath(&std::env::temp_dir().join("sc-not-there").join("deeper"));
        assert!(free_space_ok(&missing, 1).is_ok());
    }

    #[test]
    fn symlink_entry_not_extracted() {
        let t = TempDir::new("x-link");
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_ustar();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        h.set_link_name("target").unwrap();
        h.set_cksum();
        b.append_data(&mut h, "sym", &[][..]).unwrap();
        let p = t.file("l.tar");
        std::fs::write(&p, b.into_inner().unwrap()).unwrap();
        let dst = t.file("sym");
        assert_eq!(extract(&p, "sym", &dst), Err(E_LINK_NOT_COPIED));
        assert!(!dst.exists());
    }

    // ----- passwords of zip and 7z ----------------------------------------------------

    use crate::archive::{E_PASSWORD_REQUIRED, E_WRONG_PASSWORD, E_WRONG_PASSWORD_OR_DAMAGED};

    /// A zip with an AES entry, a ZipCrypto entry (both "secret") and a plain one.
    fn encrypted_zip(t: &TempDir) -> std::path::PathBuf {
        use zip::unstable::write::FileOptionsExt;
        use zip::write::SimpleFileOptions;
        let p = t.file("enc.zip");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&p).unwrap());
        let aes = SimpleFileOptions::default().with_aes_encryption(zip::AesMode::Aes256, "secret");
        z.start_file("aes.txt", aes).unwrap();
        z.write_all(b"aes data").unwrap();
        let old = SimpleFileOptions::default()
            .with_deprecated_encryption(b"secret")
            .unwrap();
        z.start_file("old.txt", old).unwrap();
        z.write_all(&b"zipcrypto data ".repeat(40)).unwrap();
        z.start_file("plain.txt", SimpleFileOptions::default())
            .unwrap();
        z.write_all(b"plain data").unwrap();
        z.finish().unwrap();
        p
    }

    /// A 7z of two files in one solid block, encrypted with "secret"; its names too if
    /// `names`.
    fn encrypted_7z(t: &TempDir, names: bool) -> std::path::PathBuf {
        use sevenz_rust2::encoder_options::{AesEncoderOptions, Lzma2Options};
        let p = t.file(if names { "names.7z" } else { "data.7z" });
        let mut a = sevenz_rust2::ArchiveWriter::create(&p).unwrap();
        a.set_content_methods(vec![
            AesEncoderOptions::new("secret".into()).into(),
            Lzma2Options::default().into(),
        ]);
        a.set_encrypt_header(names);
        for (name, data) in [("a.txt", "first"), ("b.txt", "second")] {
            let entry = sevenz_rust2::ArchiveEntry::new_file(name);
            a.push_archive_entry(entry, Some(std::io::Cursor::new(data.as_bytes().to_vec())))
                .unwrap();
        }
        a.finish().unwrap();
        p
    }

    fn index_with(p: &std::path::Path, pw: Option<&str>) -> Result<ArchiveIndex, i32> {
        let pw = pw.map(crate::archive::Password::new);
        build_index(&wpath(p), pw.as_ref(), &AtomicBool::new(false))
    }

    /// Extracts `inner` with `pw`; the text it got.
    fn open_with(
        p: &std::path::Path,
        ix: &ArchiveIndex,
        inner: &str,
        pw: Option<&str>,
    ) -> Result<String, i32> {
        let dst = p.with_extension(format!("{}-{}.out", inner, pw.unwrap_or("none")));
        let pw = pw.map(crate::archive::Password::new);
        extract_entry_with(
            &wpath(p),
            ix,
            &w(inner),
            &wpath(&dst),
            &Control::default(),
            &Counters::default(),
            &ZipPool::default(),
            pw.as_ref(),
        )?;
        Ok(std::fs::read_to_string(&dst).unwrap())
    }

    #[test]
    fn zip_entries_open_with_their_password() {
        let t = TempDir::new("x-zip-pw");
        let p = encrypted_zip(&t);
        let ix = index_with(&p, None).unwrap();
        assert!(!ix.headers_encrypted, "a zip's names are never encrypted");
        let enc = |n: &str| ix.get(&w(n)).unwrap().encrypted;
        assert!(enc("aes.txt") && enc("old.txt") && !enc("plain.txt"));
        for inner in ["aes.txt", "old.txt"] {
            assert_eq!(open_with(&p, &ix, inner, None), Err(E_PASSWORD_REQUIRED));
        }
        assert_eq!(
            open_with(&p, &ix, "aes.txt", Some("wrong")),
            Err(E_WRONG_PASSWORD)
        );
        assert!(matches!(
            open_with(&p, &ix, "old.txt", Some("wrong")),
            Err(E_WRONG_PASSWORD | E_WRONG_PASSWORD_OR_DAMAGED)
        ));
        assert_eq!(
            open_with(&p, &ix, "aes.txt", Some("secret")).unwrap(),
            "aes data"
        );
        assert!(
            open_with(&p, &ix, "old.txt", Some("secret"))
                .unwrap()
                .starts_with("zipcrypto")
        );
        assert_eq!(
            open_with(&p, &ix, "plain.txt", Some("x")).unwrap(),
            "plain data"
        );
    }

    #[test]
    fn a_7z_with_encrypted_data_lists_and_asks_when_opened() {
        let t = TempDir::new("x-7z-pw");
        let p = encrypted_7z(&t, false);
        let ix = index_with(&p, None).unwrap();
        assert!(!ix.headers_encrypted);
        assert!(ix.get(&w("b.txt")).unwrap().encrypted);
        assert_eq!(open_with(&p, &ix, "b.txt", None), Err(E_PASSWORD_REQUIRED));
        assert_eq!(
            open_with(&p, &ix, "b.txt", Some("wrong")),
            Err(E_WRONG_PASSWORD_OR_DAMAGED)
        );
        // The second of a solid block: the first is decoded on the way.
        assert_eq!(
            open_with(&p, &ix, "b.txt", Some("secret")).unwrap(),
            "second"
        );
        // Listed with the password too, the index is the same.
        let again = index_with(&p, Some("secret")).unwrap();
        assert!(!again.headers_encrypted);
    }

    #[test]
    fn a_7z_with_encrypted_names_asks_before_it_lists() {
        let t = TempDir::new("x-7z-names");
        let p = encrypted_7z(&t, true);
        assert_eq!(index_with(&p, None).err(), Some(E_PASSWORD_REQUIRED));
        assert_eq!(
            index_with(&p, Some("wrong")).err(),
            Some(E_WRONG_PASSWORD_OR_DAMAGED)
        );
        let ix = index_with(&p, Some("secret")).unwrap();
        assert!(ix.headers_encrypted);
        assert_eq!(
            open_with(&p, &ix, "a.txt", Some("secret")).unwrap(),
            "first"
        );
    }

    #[test]
    fn one_pass_over_encrypted_entries_uses_the_password() {
        let t = TempDir::new("x-pass-pw");
        for p in [encrypted_zip(&t), encrypted_7z(&t, false)] {
            let ix = index_with(&p, None).unwrap();
            let first = ix
                .get(&w(if ix.format == crate::archive::Format::Zip {
                    "aes.txt"
                } else {
                    "a.txt"
                }))
                .unwrap()
                .locator;
            let run = |pw: Option<&str>| {
                let pw = pw.map(crate::archive::Password::new);
                let mut got = String::new();
                for_each_in_order(
                    &wpath(&p),
                    &ix,
                    &|l| (*l == first).then_some(0),
                    &|| false,
                    &|| false,
                    pw.as_ref(),
                    &mut |_, r| {
                        r.read_to_string(&mut got).map_err(|_| E_DAMAGED)?;
                        Ok(false)
                    },
                )
                .map(|()| got)
            };
            assert_eq!(run(None).err(), Some(E_PASSWORD_REQUIRED), "{p:?}");
            assert!(
                run(Some("secret")).unwrap().contains("data")
                    || ix.format != crate::archive::Format::Zip
            );
            assert!(!run(Some("secret")).unwrap().is_empty(), "{p:?}");
        }
    }
}

#[cfg(test)]
mod password_tests {
    use super::*;
    use crate::archive::index::tests::{TempDir, w, wpath};
    use crate::archive::{E_WRONG_PASSWORD, Password, build_index};
    use std::io::Write;
    use std::sync::atomic::AtomicBool;
    use zip::write::SimpleFileOptions;

    fn aes(pw: &'static str) -> SimpleFileOptions {
        SimpleFileOptions::default().with_aes_encryption(zip::AesMode::Aes256, pw)
    }

    fn extract_with(p: &std::path::Path, inner: &str, pw: &str) -> Result<String, i32> {
        let ix = build_index(&wpath(p), None, &AtomicBool::new(false)).unwrap();
        let dst = p.with_extension(format!("{inner}-{pw}.out"));
        extract_entry_with(
            &wpath(p),
            &ix,
            &w(inner),
            &wpath(&dst),
            &Control::default(),
            &Counters::default(),
            &ZipPool::default(),
            Some(&Password::new(pw)),
        )?;
        Ok(std::fs::read_to_string(&dst).unwrap())
    }

    #[test]
    fn a_zip_with_two_passwords_opens_each_with_its_own() {
        let t = TempDir::new("pw-two");
        let p = t.file("two.zip");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&p).unwrap());
        for (name, pw) in [("one.txt", "one"), ("two.txt", "two")] {
            z.start_file(name, aes(pw)).unwrap();
            z.write_all(name.as_bytes()).unwrap();
        }
        z.finish().unwrap();
        assert_eq!(extract_with(&p, "one.txt", "one").unwrap(), "one.txt");
        assert_eq!(extract_with(&p, "two.txt", "one"), Err(E_WRONG_PASSWORD));
        assert_eq!(extract_with(&p, "two.txt", "two").unwrap(), "two.txt");
    }

    #[test]
    fn pkware_strong_encryption_is_not_asked_for() {
        use zip::unstable::write::FileOptionsExt;
        let t = TempDir::new("pw-strong");
        let p = t.file("strong.zip");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&p).unwrap());
        let old = SimpleFileOptions::default()
            .with_deprecated_encryption(b"x")
            .unwrap();
        z.start_file("s.txt", old).unwrap();
        z.write_all(b"data").unwrap();
        z.finish().unwrap();
        // Bit 6 of the flags, in the local and the central header: strong encryption.
        let mut bytes = std::fs::read(&p).unwrap();
        for (sig, at) in [([0x50, 0x4B, 3, 4], 6), ([0x50, 0x4B, 1, 2], 8)] {
            let start = bytes.windows(4).position(|x| x == sig).unwrap();
            bytes[start + at] |= 0x40;
        }
        std::fs::write(&p, bytes).unwrap();
        let ix = build_index(&wpath(&p), None, &AtomicBool::new(false)).unwrap();
        assert!(
            !ix.get(&w("s.txt")).unwrap().encrypted,
            "no password to ask for"
        );
        assert_eq!(extract_with(&p, "s.txt", "x"), Err(E_ENCRYPTED));
    }

    #[test]
    fn a_password_typed_in_cyrillic_is_tried_in_the_code_pages_of_windows() {
        let cp1251 = crate::archive::encoded("пароль", 1251).unwrap();
        assert_eq!(cp1251, [0xEF, 0xE0, 0xF0, 0xEE, 0xEB, 0xFC]);
        assert_eq!(
            crate::archive::encoded("пароль", 1252),
            None,
            "not without loss"
        );
        let pw = Password::new("пароль");
        let tried = crate::archive::zip_passwords(&pw);
        assert_eq!(tried[0], "пароль".as_bytes(), "UTF-8 first");
        assert_eq!(
            crate::archive::zip_passwords(&Password::new("abc")).len(),
            1
        );
        // A zip whose password was written in code page 1251 opens with it.
        let t = TempDir::new("pw-1251");
        let p = t.file("ru.zip");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&p).unwrap());
        use zip::unstable::write::FileOptionsExt;
        let old = SimpleFileOptions::default()
            .with_deprecated_encryption(&cp1251)
            .unwrap();
        z.start_file("r.txt", old).unwrap();
        z.write_all(&b"russian ".repeat(30)).unwrap();
        z.finish().unwrap();
        let mut za = zip::ZipArchive::new(std::fs::File::open(&p).unwrap()).unwrap();
        let candidates = vec!["пароль".as_bytes().to_vec(), cp1251.clone()];
        let mut f = open_zip_trying(&mut za, 0, &candidates).unwrap();
        let mut s = String::new();
        f.read_to_string(&mut s).unwrap();
        assert!(s.starts_with("russian"));
    }
}
