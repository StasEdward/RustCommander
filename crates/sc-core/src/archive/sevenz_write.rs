//! Changing a 7z: a new archive is written next to the old one and swapped in (see `swap`).
//! A 7z holds its files in compressed blocks, many files to a block. A block that keeps all
//! of its files is copied as it is, without unpacking it and without its password; a block
//! that loses some is unpacked and packed again without them. Added files become blocks of
//! their own, encrypted if anything in the archive is.

use super::change::{
    Change, Keys, Rewritten, added_bytes, refuse_clashes, refuse_taken, stored_folders,
    stored_name, time_or_now, upper,
};
use super::extract::{ArchiveHr, CHUNK, carried_hr};
use super::index::{Stored, shown_paths};
use super::pack::{PackItem, Sources, methods_7z, push_items, writer_error};
use super::sevenz_reader::{SevenBlock, block_of, blocks_of, map_err, parse_archive, password_of};
use super::streams::{XZ_BLOCK, XZ_THREADS};
use super::swap::{Rewrite, extended};
use super::tar_raw::write_hr;
use super::{
    E_DAMAGED, E_PASSWORD_REQUIRED, E_PASSWORD_UNCHECKED, E_TRAILING_DATA, E_UNSUPPORTED,
    E_WRONG_PASSWORD_OR_DAMAGED, PASS_BUFFER, Password, io_hr,
};
use crate::copy::file::{Control, Counters, E_ABORTED};
use crate::path::WPath;
use sevenz_rust2::encoder_options::Lzma2Options;
use sevenz_rust2::{
    Archive, ArchiveEntry, ArchiveWriter, BlockDecoder, EncoderConfiguration, EncoderMethod, Error,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

type Writer = ArchiveWriter<BufWriter<File>>;

/// The LZMA2 preset of new and repacked blocks: "Normal" of Alt+F5.
const PRESET: u32 = 5;

/// How many chunks a decoder may be ahead of the encoder.
const AHEAD: usize = 4;

/// One thread unpacks: with more, the decoder first reads the whole packed block, which may
/// be gigabytes, into memory.
const UNPACK_THREADS: u32 = 1;

#[cfg(test)]
type Checks = std::sync::Arc<(AtomicU64, AtomicU64)>;

#[cfg(test)]
thread_local! {
    /// Reads of the old archive so far, and the one that cancels.
    static CHECKS: RefCell<Checks> =
        RefCell::new(std::sync::Arc::new((AtomicU64::new(0), AtomicU64::new(u64::MAX))));
}

/// Waits while paused; an error once cancelled.
fn go_on(ctl: &Control) -> std::io::Result<()> {
    #[cfg(test)]
    CHECKS.with_borrow(|c| {
        if c.0.fetch_add(1, Ordering::Relaxed) >= c.1.load(Ordering::Relaxed) {
            ctl.cancel();
        }
    });
    if ctl.is_cancelled() || !ctl.wait_if_paused() {
        return Err(std::io::Error::other(ArchiveHr(E_ABORTED)));
    }
    Ok(())
}

/// The old archive, checking pause and cancel at every read.
struct Old<'a> {
    file: File,
    ctl: &'a Control,
    /// Counts the bytes read, when set.
    counters: Option<&'a Counters>,
}

impl Read for Old<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        go_on(self.ctl)?;
        let n = self.file.read(buf)?;
        if let Some(c) = self.counters {
            c.bytes_done.fetch_add(n as u64, Ordering::Relaxed);
        }
        Ok(n)
    }
}

impl Seek for Old<'_> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.file.seek(to)
    }
}

/// The archive being changed, for reading its blocks. The handles share one position:
/// one reader at a time, and each seeks first.
struct Source<'a> {
    file: &'a File,
    archive: &'a Archive,
    password: Option<&'a Password>,
    ctl: &'a Control,
    counters: &'a Counters,
}

impl<'a> Source<'a> {
    fn open(&self, count: bool) -> Result<BufReader<Old<'a>>, i32> {
        let old = Old {
            file: self.file.try_clone().map_err(|e| io_hr(&e))?,
            ctl: self.ctl,
            counters: count.then_some(self.counters),
        };
        Ok(BufReader::with_capacity(PASS_BUFFER, old))
    }

    fn encrypted(&self, block: usize) -> bool {
        self.archive.blocks[block]
            .coders
            .iter()
            .any(|c| c.encoder_method_id() == EncoderMethod::ID_AES256_SHA256)
    }

    /// The block is not compressed.
    fn stored(&self, block: usize) -> bool {
        self.archive.blocks[block].coders.iter().all(|c| {
            [EncoderMethod::ID_COPY, EncoderMethod::ID_AES256_SHA256]
                .contains(&c.encoder_method_id())
        })
    }

    /// What a failure to unpack `block` means.
    fn hr(&self, e: &Error, block: usize) -> i32 {
        let io = match e {
            Error::Io(e, _) | Error::MaybeBadPassword(e) => Some(e),
            _ => None,
        };
        if let Some(hr) =
            io.and_then(|e| carried_hr(e).or_else(|| e.raw_os_error().map(|_| io_hr(e))))
        {
            return hr;
        }
        let password = self.password.filter(|_| self.encrypted(block));
        match map_err(e, password) {
            E_DAMAGED if password.is_some() => E_WRONG_PASSWORD_OR_DAMAGED,
            hr => hr,
        }
    }
}

/// What becomes of a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    /// All of its files go.
    Drop,
    Raw,
    Repack,
}

fn fate(block: &SevenBlock, dropped: u32) -> Fate {
    match dropped {
        d if d == block.files => Fate::Drop,
        0 if block.raw => Fate::Raw,
        _ => Fate::Repack,
    }
}

/// From the decoder of a block to its encoder.
enum Part {
    Data(Vec<u8>),
    /// The file ends here.
    End,
    Failed(i32),
}

/// The data of one file of a block being unpacked.
struct PartReader {
    from: Rc<RefCell<Receiver<Part>>>,
    chunk: Vec<u8>,
    at: usize,
    ended: bool,
}

impl Read for PartReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while self.at == self.chunk.len() {
            if self.ended {
                return Ok(0);
            }
            match self.from.borrow_mut().recv() {
                Ok(Part::Data(d)) => (self.chunk, self.at) = (d, 0),
                Ok(Part::End) => self.ended = true,
                Ok(Part::Failed(hr)) => return Err(std::io::Error::other(ArchiveHr(hr))),
                // The decoder ended without a word: it panicked.
                Err(_) => return Err(std::io::Error::other(ArchiveHr(E_DAMAGED))),
            }
        }
        let n = buf.len().min(self.chunk.len() - self.at);
        buf[..n].copy_from_slice(&self.chunk[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// Unpacks `block` and sends the data of its files that `wanted` names (by index). All of
/// the block is read, so every checksum in it is checked.
fn unpack(
    src: &Source<'_>,
    block: usize,
    wanted: &dyn Fn(usize) -> bool,
    count: bool,
    to: &SyncSender<Part>,
) -> Result<(), i32> {
    let mut input = src.open(count)?;
    let password = password_of(src.password);
    let decoder = BlockDecoder::new(UNPACK_THREADS, block, src.archive, &password, &mut input);
    // The entries come in the order of the archive's list, starting with the block's first.
    let mut index = src.archive.stream_map.block_first_file_index[block];
    let damaged = if src.encrypted(block) {
        E_WRONG_PASSWORD_OR_DAMAGED
    } else {
        E_DAMAGED
    };
    let mut failure = None;
    let mut gone = false;
    let done = decoder.for_each_entries(&mut |e, r| {
        let i = index;
        index += 1;
        if !e.has_stream {
            return Ok(true);
        }
        let wanted = wanted(i); // the rest is read too, for its checksum
        loop {
            // A well packed block gives much data for one read of the archive.
            go_on(src.ctl)?;
            let mut chunk = vec![0u8; CHUNK];
            let mut n = 0;
            while n < CHUNK {
                match r.read(&mut chunk[n..]) {
                    Ok(0) => break,
                    Ok(k) => n += k,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => {
                        let disk = || e.raw_os_error().map(|_| io_hr(&e));
                        failure = Some(carried_hr(&e).or_else(disk).unwrap_or(damaged));
                        return Ok(false);
                    }
                }
            }
            chunk.truncate(n);
            let last = n < CHUNK;
            gone = wanted
                && (to.send(Part::Data(chunk)).is_err() || (last && to.send(Part::End).is_err()));
            if last || gone {
                return Ok(!gone);
            }
        }
    });
    match (failure, done) {
        (Some(hr), _) => Err(hr),
        (None, Err(e)) => Err(src.hr(&e, block)),
        (None, Ok(_)) => Ok(()),
    }
}

/// The coders of a new block, packing on several threads as a tar.xz.
fn methods(password: Option<&Password>, stored: bool) -> Vec<EncoderConfiguration> {
    let mut methods = methods_7z(password, None);
    if !stored {
        methods.pop();
        methods.push(Lzma2Options::from_level_mt(PRESET, XZ_THREADS, XZ_BLOCK).into());
    }
    methods
}

/// Unpacks `block` and packs `entries` (index in the archive, entry with its new name; in
/// the order of the archive) as a new one, encrypted and stored as the block was.
fn repack(
    src: &Source<'_>,
    w: &mut Writer,
    block: usize,
    entries: Vec<(usize, ArchiveEntry)>,
    count: bool,
) -> Result<(), i32> {
    let password = src.password.filter(|_| src.encrypted(block));
    w.set_content_methods(methods(password, src.stored(block)));
    let wanted: HashSet<usize> = entries.iter().map(|e| e.0).collect();
    #[cfg(test)]
    let checks = CHECKS.with_borrow(Checks::clone);
    let (to, from) = sync_channel(AHEAD);
    let (unpacked, packed) = std::thread::scope(|s| {
        let decoder = s.spawn(move || {
            #[cfg(test)]
            CHECKS.set(checks);
            let done = super::guarded(|| unpack(src, block, &|i| wanted.contains(&i), count, &to));
            if let Err(hr) = done {
                let _ = to.send(Part::Failed(hr));
            }
            done
        });
        let from = Rc::new(RefCell::new(from));
        let readers = entries
            .iter()
            .map(|_| {
                sevenz_rust2::SourceReader::new(PartReader {
                    from: from.clone(),
                    chunk: Vec::new(),
                    at: 0,
                    ended: false,
                })
            })
            .collect();
        let entries = entries.into_iter().map(|e| e.1).collect();
        let packed = w
            .push_archive_entries(entries, readers)
            .map(drop)
            .map_err(|e| writer_error(e, &write_hr));
        // Every reader is gone: a decoder still sending finds no one there and ends.
        drop(from);
        (decoder.join().unwrap_or(Err(E_DAMAGED)), packed)
    });
    packed?;
    unpacked
}

/// Fails unless `password` opens the archive's encrypted blocks: a mistyped one must not
/// encrypt new files. Unpacks the smallest of them that uses a method the app knows and can
/// tell: one with checksums, or a compressed one, which another password makes nonsense of.
fn check_password(src: &Source<'_>) -> Result<(), i32> {
    let summed: HashSet<usize> = (0..src.archive.files.len())
        .filter(|&i| src.archive.files[i].has_crc)
        .filter_map(|i| block_of(src.archive, i))
        .collect();
    let mut blocks: Vec<usize> = (0..src.archive.blocks.len())
        .filter(|&b| src.encrypted(b) && (summed.contains(&b) || !src.stored(b)))
        .collect();
    if blocks.is_empty() {
        return Err(E_PASSWORD_UNCHECKED);
    }
    blocks.sort_by_key(|&b| {
        let size = src.archive.blocks[b].get_unpack_size();
        (!summed.contains(&b), size)
    });
    let mut result = Ok(());
    for b in blocks {
        let (to, _from) = sync_channel(AHEAD);
        result = unpack(src, b, &|_| false, false, &to);
        if result != Err(E_UNSUPPORTED) {
            break;
        }
    }
    result
}

/// `E_TRAILING_DATA` if the file goes on after the end of the archive.
fn refuse_trailing(file: &File) -> Result<(), i32> {
    let mut f = file;
    let mut head = [0u8; 32];
    f.seek(SeekFrom::Start(0)).map_err(|e| io_hr(&e))?;
    f.read_exact(&mut head).map_err(|_| E_DAMAGED)?;
    let number = |at: usize| u64::from_le_bytes(head[at..at + 8].try_into().expect("8 bytes"));
    let end = number(12)
        .checked_add(number(20))
        .and_then(|n| n.checked_add(32))
        .ok_or(E_DAMAGED)?;
    if file.metadata().map_err(|e| io_hr(&e))?.len() > end {
        return Err(E_TRAILING_DATA);
    }
    Ok(())
}

/// Rewrites the 7z `archive` with `changes`. The caller holds the archive's write gate and
/// has settled conflicts.
pub(crate) fn rewrite(
    archive: &WPath,
    changes: &[Change],
    password: Option<&Password>,
    ctl: &Control,
    counters: &Counters,
) -> Result<Rewritten, i32> {
    if ctl.is_cancelled() {
        return Err(E_ABORTED);
    }
    let (mut rw, file) = Rewrite::begin(archive, added_bytes(changes)?)?;
    let handle = file.try_clone().map_err(|e| io_hr(&e))?;
    let (mut old, names_encrypted) = parse_archive(&mut BufReader::new(handle), password)?;
    // New entries have attributes. Windows cannot open a 7z where only some have them (its
    // reader takes the list of which for the attributes): the others get plain ones.
    let new = |c: &Change| matches!(c, Change::AddFile { .. } | Change::AddDir { .. });
    if changes.iter().any(new) {
        for f in old.files.iter_mut().filter(|f| !f.has_windows_attributes) {
            f.has_windows_attributes = true;
            f.windows_attributes = if f.is_directory { 0x10 } else { 0x80 };
        }
    }
    refuse_trailing(&file)?;
    let src = Source {
        file: &file,
        archive: &old,
        password,
        ctl,
        counters,
    };

    // An anti-item is not listed: it stays under its name.
    let stored: Vec<(String, Stored)> = old
        .files
        .iter()
        .map(|f| match (f.is_anti_item, f.is_directory) {
            (true, _) => (String::new(), Stored::File),
            (_, true) => (f.name.clone(), Stored::Dir),
            _ => (f.name.clone(), Stored::File),
        })
        .collect();
    let keys = Keys::new(changes);
    refuse_clashes(&stored, &keys)?;
    let shown = shown_paths(&stored);
    let folders = stored_folders(&stored, &shown);

    let map = blocks_of(&old);
    let mut gone = vec![0u32; map.blocks.len()];
    let mut kept: Vec<Option<ArchiveEntry>> = Vec::with_capacity(old.files.len());
    let mut copies: Vec<(usize, Vec<String>)> = Vec::new();
    for (i, f) in old.files.iter().enumerate() {
        let Some(n) = shown[i].as_deref() else {
            kept.push(Some(f.clone()));
            continue;
        };
        if keys.dropped(n, false) {
            if let Some(b) = map.block_of[i] {
                gone[b as usize] += 1;
            }
            kept.push(None);
            continue;
        }
        let mut e = f.clone();
        if let Some(new) = keys.renamed(n, &f.name, &folders) {
            e.name = new;
        }
        kept.push(Some(e));
        let to = keys.copies(n, &f.name, &folders);
        if !to.is_empty() {
            copies.push((i, to));
        }
    }
    let moved = kept.iter().zip(&old.files).filter_map(|(k, f)| {
        let k = k.as_ref().filter(|k| k.name != f.name)?;
        Some((k.name.clone(), f.is_directory))
    });
    let copied = copies.iter().flat_map(|(i, names)| {
        let dir = old.files[*i].is_directory;
        names.iter().map(move |n| (n.clone(), dir))
    });
    let stay = kept
        .iter()
        .zip(&old.files)
        .zip(&shown)
        .filter_map(|((k, f), n)| {
            k.as_ref().filter(|k| k.name == f.name)?;
            Some((n.as_deref()?, &*f.name, f.is_directory))
        });
    let there = refuse_taken(changes, &folders, moved.chain(copied), stay)?;
    let fates: Vec<Fate> = map
        .blocks
        .iter()
        .zip(&gone)
        .map(|(b, &gone)| fate(b, gone))
        .collect();

    let adds = changes.iter().any(|c| matches!(c, Change::AddFile { .. }));
    let encrypted = names_encrypted || map.blocks.iter().any(|b| b.encrypted);
    let unpacks_encrypted = fates
        .iter()
        .zip(&map.blocks)
        .any(|(f, b)| *f == Fate::Repack && b.encrypted)
        || copies
            .iter()
            .filter_map(|(i, _)| map.block_of[*i])
            .any(|b| map.blocks[b as usize].encrypted);
    if (adds && encrypted) || unpacks_encrypted {
        if password.is_none() {
            return Err(E_PASSWORD_REQUIRED);
        }
        // Encrypted names have shown that it is right.
        if !names_encrypted {
            check_password(&src)?;
        }
    }

    let mut w = ArchiveWriter::new(BufWriter::with_capacity(CHUNK, rw.create_temp()?))
        .map_err(|e| writer_error(e, &write_hr))?;
    let mut count = 0;
    // `push_raw_block` hands out references into `old.files`: the offset is the index.
    let base = old.files.as_ptr() as usize;
    let index_of = |e: &ArchiveEntry| {
        (std::ptr::from_ref(e) as usize - base) / std::mem::size_of::<ArchiveEntry>()
    };
    for (b, fate) in fates.iter().enumerate() {
        match fate {
            Fate::Drop => {}
            Fate::Raw => {
                let mut input = src.open(true)?;
                w.push_raw_block(&old, b, &mut input, |e| {
                    kept[index_of(e)]
                        .as_ref()
                        .map_or_else(|| e.name.clone(), |k| k.name.clone())
                })
                .map_err(|e| src.hr(&e, b))?;
                count += map.blocks[b].files as usize;
            }
            Fate::Repack => {
                let entries: Vec<(usize, ArchiveEntry)> = (0..old.files.len())
                    .filter(|&i| block_of(&old, i) == Some(b))
                    .filter_map(|i| Some((i, kept[i].clone()?)))
                    .collect();
                count += entries.len();
                repack(&src, &mut w, b, entries, true)?;
            }
        }
    }
    count += copy_within(&src, &mut w, &map.block_of, copies)?;
    for (i, e) in kept.into_iter().enumerate() {
        if let (Some(e), None) = (e, map.block_of[i]) {
            push_empty(&mut w, e)?;
            count += 1;
        }
    }

    let key = password.filter(|_| encrypted);
    w.set_content_methods(methods(key, false));
    count += add_new(&mut w, changes, &folders, &there, ctl, counters)?;
    w.set_encrypt_header(names_encrypted);
    let new = w.finish().map_err(|e| write_hr(&e))?;
    let new = new.into_inner().map_err(|e| io_hr(e.error()))?;

    // What cannot be read back must not replace the original.
    let handle = new.try_clone().map_err(|e| io_hr(&e))?;
    let (back, hidden) =
        parse_archive(&mut BufReader::new(handle), password).map_err(|_| super::E_PACK_FAILED)?;
    if back.files.len() != count || hidden != names_encrypted {
        return Err(super::E_PACK_FAILED);
    }
    if ctl.is_cancelled() {
        return Err(E_ABORTED);
    }
    drop(file);
    rw.commit(new)?;
    Ok(Rewritten::default())
}

/// A folder, an empty file or an anti-item: an entry without data.
fn push_empty(w: &mut Writer, e: ArchiveEntry) -> Result<(), i32> {
    w.push_archive_entry::<&[u8]>(e, None)
        .map(drop)
        .map_err(|e| writer_error(e, &write_hr))
}

/// Packs the copies made inside the archive: new blocks from the unpacked old ones, one
/// round for each further copy of a file. Returns how many entries were written.
fn copy_within(
    src: &Source<'_>,
    w: &mut Writer,
    block_of: &[Option<u32>],
    mut copies: Vec<(usize, Vec<String>)>,
) -> Result<usize, i32> {
    let mut count = 0;
    while !copies.is_empty() {
        let mut by_block: HashMap<u32, Vec<(usize, ArchiveEntry)>> = HashMap::new();
        for (i, names) in &mut copies {
            let mut e = src.archive.files[*i].clone();
            e.name = names.remove(0);
            count += 1;
            match block_of[*i] {
                Some(b) => by_block.entry(b).or_default().push((*i, e)),
                None => push_empty(w, e)?,
            }
        }
        copies.retain(|(_, names)| !names.is_empty());
        let mut by_block: Vec<_> = by_block.into_iter().collect();
        by_block.sort_by_key(|b| b.0);
        for (b, entries) in by_block {
            repack(src, w, b as usize, entries, false)?;
        }
    }
    Ok(count)
}

/// Adds the new folders and files; returns how many.
fn add_new(
    w: &mut Writer,
    changes: &[Change],
    folders: &HashMap<String, String>,
    there: &HashSet<String>,
    ctl: &Control,
    counters: &Counters,
) -> Result<usize, i32> {
    let mut items = Vec::new();
    for c in changes {
        items.push(match c {
            Change::AddDir { inner } if there.contains(&upper(inner)) => continue,
            Change::AddDir { inner } => PackItem {
                source: None,
                inner: stored_name(inner, folders),
                size: 0,
                mtime: time_or_now(0),
                attrs: 0,
            },
            Change::AddFile {
                inner,
                source,
                mtime,
                attrs,
            } => PackItem {
                source: Some(source.clone()),
                inner: stored_name(inner, folders),
                size: std::fs::metadata(extended(source))
                    .map_err(|e| io_hr(&e))?
                    .len(),
                mtime: time_or_now(*mtime),
                attrs: *attrs,
            },
            _ => continue,
        });
    }
    let failed_on = RefCell::new(None);
    let files_done = AtomicU64::new(0);
    let sources = Sources {
        ctl,
        counters,
        failed_on: &failed_on,
        files_done: &files_done,
    };
    push_items(w, &items, &sources)?;
    Ok(items.len())
}

#[cfg(test)]
mod tests {
    use super::super::{E_DUPLICATE_NAMES, E_FILE_READ_ONLY};
    use super::*;
    use crate::archive::index::tests::{TempDir, wpath};
    use crate::archive::index::{ArchiveIndex, build_index};
    use sevenz_rust2::SourceReader;
    use std::io::Write;
    use std::path::Path;
    use std::sync::atomic::AtomicBool;

    const TIME: u64 = 132_000_000_000_000_000;

    fn pw(s: &str) -> Password {
        Password::new(s)
    }

    fn go(p: &Path, changes: &[Change], password: Option<&str>) -> Result<Rewritten, i32> {
        rewrite(
            &wpath(p),
            changes,
            password.map(pw).as_ref(),
            &Control::default(),
            &Counters::default(),
        )
    }

    fn entry(name: &str) -> ArchiveEntry {
        let mut e = ArchiveEntry::new_file(name);
        e.has_last_modified_date = true;
        e.last_modified_date = TIME.into();
        // Without them Windows' tar unpacks a file that no one may read.
        e.has_windows_attributes = true;
        e.windows_attributes = 0x20;
        e
    }

    type Files<'a> = &'a [(&'a str, &'a [u8])];

    /// Writes a 7z: each of `blocks` packed together, then `folders`.
    fn make(p: &Path, blocks: &[Files<'_>], folders: &[&str], key: Option<&str>, hide: bool) {
        make_at(p, blocks, folders, key, hide, Some(1));
    }

    fn make_at(
        p: &Path,
        blocks: &[Files<'_>],
        folders: &[&str],
        key: Option<&str>,
        hide: bool,
        preset: Option<u32>,
    ) {
        let mut w = ArchiveWriter::create(p).unwrap();
        w.set_content_methods(methods_7z(key.map(pw).as_ref(), preset));
        w.set_encrypt_header(hide);
        for b in blocks {
            w.push_archive_entries(
                b.iter().map(|f| entry(f.0)).collect(),
                b.iter().map(|f| SourceReader::new(f.1)).collect(),
            )
            .unwrap();
        }
        for f in folders {
            let mut e = ArchiveEntry::new_directory(f);
            e.has_windows_attributes = true;
            e.windows_attributes = 0x10;
            w.push_archive_entry::<&[u8]>(e, None).unwrap();
        }
        w.finish().unwrap();
    }

    fn sample(p: &Path, key: Option<&str>, hide: bool) {
        make(
            p,
            &[
                &[("d/a.txt", b"aaaa"), ("d/b.txt", b"bbbb"), ("c.txt", b"cc")],
                &[("z.txt", b"zzzzzz")],
            ],
            &["d", "e"],
            key,
            hide,
        );
    }

    /// Every entry: its name, its data, and its attributes and times. Reading checks the CRCs.
    fn read(p: &Path, key: Option<&str>) -> Vec<(ArchiveEntry, Vec<u8>)> {
        let password = password_of(key.map(pw).as_ref());
        let mut r = sevenz_rust2::ArchiveReader::open(p, password).unwrap();
        let mut all = Vec::new();
        r.for_each_entries(|e, d| {
            let mut v = Vec::new();
            d.read_to_end(&mut v)?;
            all.push((e.clone(), v));
            Ok(true)
        })
        .unwrap();
        all
    }

    /// `name = data`, or `name/` for a folder; sorted.
    fn told(p: &Path, key: Option<&str>) -> Vec<String> {
        let mut v: Vec<String> = read(p, key)
            .iter()
            .map(|(e, d)| match e.is_directory {
                true => format!("{}/", e.name),
                false => format!("{} = {}", e.name, String::from_utf8_lossy(d)),
            })
            .collect();
        v.sort();
        v
    }

    fn archive(p: &Path, key: Option<&str>) -> (Archive, bool) {
        parse_archive(&mut File::open(p).unwrap(), key.map(pw).as_ref()).unwrap()
    }

    fn index(p: &Path, key: Option<&str>) -> ArchiveIndex {
        build_index(&wpath(p), key.map(pw).as_ref(), &AtomicBool::new(false)).unwrap()
    }

    /// The names the panel shows at the top of the archive.
    fn top(p: &Path, key: Option<&str>) -> Vec<String> {
        let ix = index(p, key);
        let shown = ix.list(&[]).unwrap_or_default();
        let mut v: Vec<String> = shown
            .iter()
            .map(|e| String::from_utf16_lossy(&e.entry.name))
            .collect();
        v.sort();
        v
    }

    /// The packed bytes of each block.
    fn packed(p: &Path, key: Option<&str>) -> Vec<Vec<u8>> {
        let a = archive(p, key).0;
        let bytes = std::fs::read(p).unwrap();
        a.pack_sizes()
            .iter()
            .zip(a.stream_map.pack_stream_offsets())
            .map(|(&size, &at)| {
                let at = (32 + a.pack_pos() + at) as usize;
                bytes[at..at + size as usize].to_vec()
            })
            .collect()
    }

    fn only(t: &TempDir, p: &Path) {
        let left: Vec<_> = std::fs::read_dir(&t.0)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|e| e != p)
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    /// `changes` fail with `hr` and leave the archive as it was, and nothing next to it.
    fn fails(t: &TempDir, p: &Path, changes: &[Change], key: Option<&str>, hr: i32) {
        let before = std::fs::read(p).unwrap();
        let got = go(p, changes, key).map(drop);
        assert_eq!(got, Err(hr), "{:x?}", got.err());
        assert!(before == std::fs::read(p).unwrap(), "changed");
        only(t, p);
    }

    fn source(data: &[u8]) -> (TempDir, WPath) {
        // Tests run at the same time: each source has its own folder.
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let t = TempDir::new(&format!("7w-src-{n}"));
        let p = t.file("new.txt");
        std::fs::write(&p, data).unwrap();
        let w = wpath(&p);
        (t, w)
    }

    fn add(inner: &str, source: &WPath) -> Change {
        Change::AddFile {
            inner: inner.into(),
            source: source.clone(),
            mtime: TIME + 10_000_000,
            attrs: 0x21,
        }
    }

    fn mkdir(inner: &str) -> Change {
        let inner = inner.into();
        Change::AddDir { inner }
    }

    fn delete(inner: &str) -> Change {
        let inner = inner.into();
        Change::Delete { inner }
    }

    fn rename(from: &str, to: &str) -> Change {
        let (from, to) = (from.into(), to.into());
        Change::Rename { from, to }
    }

    fn copy(from: &str, to: &str) -> Change {
        let (from, to) = (from.into(), to.into());
        Change::Copy { from, to }
    }

    #[test]
    fn add_replace_delete_rename_copy() {
        let t = TempDir::new("7w-all");
        let p = t.file("a.7z");
        sample(&p, None, false);
        let (_s, src) = source(b"new data");
        let changes = [
            add("d\\new.txt", &src),
            add("c.txt", &src),
            mkdir("d\\sub"),
            delete("d\\b.txt"),
            rename("z.txt", "d\\y.txt"),
            copy("d\\a.txt", "e\\1.txt"),
            copy("d\\a.txt", "e\\2.txt"),
            Change::CopyTree {
                from: "d".into(),
                to: "k".into(),
            },
        ];
        // The copy of the folder takes the file that is deleted from it too, as in a zip.
        let expected = told_after(&changes, &t);
        go(&p, &changes, None).unwrap();
        only(&t, &p);
        assert_eq!(told(&p, None), expected);
        let e = read(&p, None)
            .into_iter()
            .find(|e| e.0.name == "d/new.txt")
            .unwrap()
            .0;
        assert_eq!(u64::from(e.last_modified_date), TIME + 10_000_000);
        assert_eq!(e.windows_attributes & 0x27, 0x21);
        windows_tar_reads(&t, &p);
    }

    /// What a zip with the same contents holds after the same changes.
    fn told_after(changes: &[Change], t: &TempDir) -> Vec<String> {
        let z = t.file("same.zip");
        let mut w = zip::ZipWriter::new(File::create(&z).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        for (n, d) in [
            ("d/a.txt", "aaaa"),
            ("d/b.txt", "bbbb"),
            ("c.txt", "cc"),
            ("z.txt", "zzzzzz"),
        ] {
            w.start_file(n, o).unwrap();
            w.write_all(d.as_bytes()).unwrap();
        }
        w.add_directory("d/", o).unwrap();
        w.add_directory("e/", o).unwrap();
        w.finish().unwrap();
        crate::archive::zip_write::rewrite(
            &wpath(&z),
            changes,
            &Control::default(),
            &Counters::default(),
        )
        .unwrap();
        let mut a = zip::ZipArchive::new(File::open(&z).unwrap()).unwrap();
        let mut v: Vec<String> = (0..a.len())
            .map(|i| {
                let mut f = a.by_index(i).unwrap();
                let mut s = String::new();
                f.read_to_string(&mut s).unwrap();
                let name = f.name().unwrap().into_owned();
                match f.is_dir() {
                    true => name,
                    false => format!("{name} = {s}"),
                }
            })
            .collect();
        v.sort();
        drop(a);
        std::fs::remove_file(&z).unwrap();
        v
    }

    /// Windows' own tar lists and unpacks the archive.
    fn windows_tar_reads(t: &TempDir, p: &Path) {
        let run = |args: &[&str]| {
            let o = std::process::Command::new(r"C:\Windows\System32\tar.exe")
                .args(args)
                .arg(p)
                .current_dir(&t.0)
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&o.stderr);
            assert!(o.status.success(), "{args:?}: {said}");
            String::from_utf8_lossy(&o.stdout).lines().count()
        };
        let entries = read(p, None);
        assert_eq!(run(&["-tf"]), entries.len());
        run(&["-xf"]);
        for (e, d) in entries {
            let path = t.0.join(e.name.replace('/', "\\"));
            if e.is_directory {
                assert!(path.is_dir());
            } else {
                let got = std::fs::read(&path);
                assert_eq!(got.unwrap_or_else(|x| panic!("{}: {x}", e.name)), d);
                crate::archive::extract::tests_set_attributes(&path, 0x80);
            }
        }
    }

    #[test]
    fn untouched_blocks_are_copied_byte_for_byte() {
        let t = TempDir::new("7w-raw");
        let p = t.file("a.7z");
        sample(&p, None, false);
        let old = packed(&p, None);
        let (_s, src) = source(b"new");
        go(&p, &[add("n.txt", &src), rename("d\\a.txt", "x.txt")], None).unwrap();
        let new = packed(&p, None);
        assert_eq!(new.len(), 3);
        assert_eq!(new[..2], old[..]);
        // A whole block that goes takes nothing else with it.
        go(&p, &[delete("z.txt")], None).unwrap();
        let after = packed(&p, None);
        assert_eq!(after, [new[0].clone(), new[2].clone()]);
    }

    #[test]
    fn a_repacked_block_keeps_contents_times_and_attributes() {
        let t = TempDir::new("7w-meta");
        let p = t.file("a.7z");
        let mut a = entry("run.sh");
        a.has_windows_attributes = true;
        a.windows_attributes = 0x81ED_8020; // a file, 0755
        a.has_creation_date = true;
        a.creation_date = (TIME + 1).into();
        a.has_access_date = true;
        a.access_date = (TIME + 2).into();
        let mut link = entry("link");
        link.has_windows_attributes = true;
        link.windows_attributes = 0xA1FF_8020;
        let mut w = ArchiveWriter::create(&p).unwrap();
        w.push_archive_entries(
            vec![entry("gone"), a, entry("mid"), link, entry("last")],
            [&b"1"[..], b"#!", b"3", b"run.sh", b"5"]
                .map(SourceReader::new)
                .into(),
        )
        .unwrap();
        w.finish().unwrap();
        let before = read(&p, None);
        go(&p, &[delete("gone"), delete("mid"), delete("last")], None).unwrap();
        let after = read(&p, None);
        assert_eq!(after.len(), 2);
        for ((new, data), i) in after.iter().zip([1, 3]) {
            let (old, was) = &before[i];
            assert_eq!(data, was);
            let of = |e: &ArchiveEntry| {
                (
                    e.name.clone(),
                    (e.has_windows_attributes, e.windows_attributes),
                    (e.has_creation_date, u64::from(e.creation_date)),
                    (e.has_access_date, u64::from(e.access_date)),
                    (e.has_last_modified_date, u64::from(e.last_modified_date)),
                )
            };
            assert_eq!(of(new), of(old));
        }
    }

    #[test]
    fn a_stored_block_stays_stored() {
        for key in [None, Some("k")] {
            let t = TempDir::new("7w-stored");
            let p = t.file("a.7z");
            let mut w = ArchiveWriter::create(&p).unwrap();
            w.set_content_methods(methods_7z(key.map(pw).as_ref(), None));
            w.set_encrypt_header(false);
            w.push_archive_entries(
                vec![entry("a"), entry("b")],
                [&[1u8; 100][..], &[2u8; 5000]]
                    .map(SourceReader::new)
                    .into(),
            )
            .unwrap();
            w.finish().unwrap();
            go(&p, &[delete("a")], key).unwrap();
            let coders = &archive(&p, None).0.blocks[0].coders;
            assert!(
                coders
                    .iter()
                    .any(|c| c.encoder_method_id() == EncoderMethod::ID_COPY)
            );
            assert_eq!(coders.len(), 1 + usize::from(key.is_some()));
            assert_eq!(read(&p, key)[0].1, [2u8; 5000]);
        }
    }

    #[test]
    fn a_block_without_crc_is_repacked() {
        let block = |raw| SevenBlock {
            encrypted: false,
            raw,
            files: 3,
        };
        assert_eq!(fate(&block(true), 0), Fate::Raw);
        assert_eq!(fate(&block(false), 0), Fate::Repack);
        assert_eq!(fate(&block(true), 1), Fate::Repack);
        assert_eq!(fate(&block(false), 3), Fate::Drop);
    }

    #[test]
    fn the_last_entry_leaves_an_empty_7z() {
        for (key, hide) in [(None, false), (Some("k"), true)] {
            let t = TempDir::new("7w-empty");
            let p = t.file("a.7z");
            make(&p, &[&[("a.txt", b"a")]], &[], key, hide);
            go(&p, &[delete("a.txt")], key).unwrap();
            assert!(top(&p, key).is_empty());
            let (_s, src) = source(b"again");
            go(&p, &[add("b.txt", &src)], key).unwrap();
            assert_eq!(told(&p, key), ["b.txt = again"]);
        }
    }

    #[test]
    fn empty_files_and_folders_stay() {
        let t = TempDir::new("7w-none");
        let p = t.file("a.7z");
        let mut w = ArchiveWriter::create(&p).unwrap();
        // The empty file lies between two files of the block.
        w.push_archive_entry(entry("a"), Some(&b"1"[..])).unwrap();
        w.push_archive_entry::<&[u8]>(entry("empty"), None).unwrap();
        w.push_archive_entry(entry("b"), Some(&b"2"[..])).unwrap();
        w.finish().unwrap();
        let (_s, src) = source(b"");
        let changes = [
            delete("a"),
            rename("empty", "none"),
            copy("empty", "none 2"),
            add("new", &src),
        ];
        go(&p, &changes, None).unwrap();
        assert_eq!(told(&p, None), ["b = 2", "new = ", "none 2 = ", "none = "]);
    }

    #[test]
    fn an_encrypted_archive_stays_encrypted() {
        for hide in [false, true] {
            let t = TempDir::new("7w-enc");
            let p = t.file("a.7z");
            sample(&p, Some("k"), hide);
            let (_s, src) = source(b"new");
            let change = [add("new.txt", &src), delete("c.txt"), copy("z.txt", "y")];
            fails(&t, &p, &change, None, E_PASSWORD_REQUIRED);
            for c in &change[1..] {
                fails(&t, &p, std::slice::from_ref(c), None, E_PASSWORD_REQUIRED);
            }
            go(&p, &change, Some("k")).unwrap();
            let (a, hidden) = archive(&p, Some("k"));
            assert_eq!(hidden, hide, "names");
            assert!(blocks_of(&a).blocks.iter().all(|b| b.encrypted));
            assert_eq!(
                told(&p, Some("k")),
                [
                    "d/",
                    "d/a.txt = aaaa",
                    "d/b.txt = bbbb",
                    "e/",
                    "new.txt = new",
                    "y = zzzzzz",
                    "z.txt = zzzzzz"
                ]
            );
        }
    }

    #[test]
    fn rename_and_new_folder_need_no_password() {
        let t = TempDir::new("7w-nopw");
        let p = t.file("a.7z");
        sample(&p, Some("k"), false);
        // Nor does deleting a whole block.
        let changes = [rename("d\\a.txt", "n.txt"), mkdir("f"), delete("z.txt")];
        go(&p, &changes, None).unwrap();
        assert_eq!(
            told(&p, Some("k")),
            [
                "c.txt = cc",
                "d/",
                "d/b.txt = bbbb",
                "e/",
                "f/",
                "n.txt = aaaa"
            ]
        );
        assert!(!archive(&p, None).1);
    }

    #[test]
    fn a_wrong_password_writes_nothing() {
        let (_s, src) = source(b"new");
        for hide in [false, true] {
            let t = TempDir::new("7w-wrong");
            let p = t.file("a.7z");
            sample(&p, Some("k"), hide);
            for c in [add("n", &src), delete("c.txt"), copy("c.txt", "n")] {
                fails(&t, &p, &[c], Some("no"), E_WRONG_PASSWORD_OR_DAMAGED);
            }
        }
    }

    #[test]
    fn plain_blocks_stay_plain() {
        let t = TempDir::new("7w-mixed");
        let p = t.file("a.7z");
        let mut w = ArchiveWriter::create(&p).unwrap();
        w.set_encrypt_header(false);
        for key in [None, Some("k")] {
            w.set_content_methods(methods_7z(key.map(pw).as_ref(), Some(1)));
            let n = key.unwrap_or("p");
            w.push_archive_entries(
                vec![entry(&format!("{n}1")), entry(&format!("{n}2"))],
                [&b"one"[..], b"two"].map(SourceReader::new).into(),
            )
            .unwrap();
        }
        w.finish().unwrap();
        // The plain block needs no password, and is not encrypted by one.
        go(&p, &[delete("p1")], None).unwrap();
        go(&p, &[copy("p2", "p3")], Some("k")).unwrap();
        let blocks = blocks_of(&archive(&p, None).0).blocks;
        let encrypted: Vec<bool> = blocks.iter().map(|b| b.encrypted).collect();
        assert_eq!(encrypted, [false, true, false]);
        assert_eq!(told(&p, Some("k")).len(), 4);
    }

    #[test]
    fn what_needs_the_password() {
        let (_s, src) = source(b"new");
        let t = TempDir::new("7w-needs");
        let of = |name: &str, key: Option<&str>, hide| {
            let p = t.file(name);
            sample(&p, key, hide);
            index(&p, key)
        };
        let plain = of("p.7z", None, false);
        let visible = of("v.7z", Some("k"), false);
        let hidden = of("h.7z", Some("k"), true);
        assert!(!plain.encrypted() && visible.encrypted() && hidden.encrypted());
        for (change, needed) in [
            (add("n", &src), true),
            (delete("d\\a.txt"), true),
            (add("c.txt", &src), true),
            (copy("d\\a.txt", "n"), true),
            (delete("z.txt"), false),
            (rename("d\\a.txt", "n"), false),
            (mkdir("n"), false),
            (delete("e"), false),
            (copy("e", "n"), false),
        ] {
            let c = std::slice::from_ref(&change);
            assert!(!plain.write_needs_password(c), "{change:?}");
            assert_eq!(visible.write_needs_password(c), needed, "{change:?}");
            assert!(hidden.write_needs_password(c), "{change:?}");
            // And the writer agrees.
            let p = t.file("v.7z");
            let kept = std::fs::read(&p).unwrap();
            let got = go(&p, c, None).map(drop);
            let want = if needed {
                Err(E_PASSWORD_REQUIRED)
            } else {
                Ok(())
            };
            assert_eq!(got, want, "{change:?}");
            std::fs::write(&p, kept).unwrap();
        }
        // All of a block, one by one.
        let all = [delete("d\\a.txt"), delete("d\\b.txt"), delete("c.txt")];
        assert!(!visible.write_needs_password(&all));
        assert!(visible.write_needs_password(&all[..2]));
    }

    #[test]
    fn refusals_leave_the_archive_as_it_was() {
        let t = TempDir::new("7w-refuse");
        let p = t.file("a.7z");
        sample(&p, None, false);
        let missing = wpath(&t.file("missing"));
        fails(&t, &p, &[add("n", &missing)], None, 0x8007_0002_u32 as i32);

        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(b"signature").unwrap();
        drop(f);
        fails(&t, &p, &[mkdir("n")], None, E_TRAILING_DATA);

        make(
            &p,
            &[&[("x", b"1"), ("X", b"2"), ("y", b"3")]],
            &[],
            None,
            false,
        );
        fails(&t, &p, &[delete("x")], None, E_DUPLICATE_NAMES);
        go(&p, &[rename("y", "z")], None).unwrap();
        assert_eq!(told(&p, None), ["X = 2", "x = 1", "z = 3"]);

        crate::archive::extract::tests_set_attributes(&p, 1);
        fails(&t, &p, &[mkdir("n")], None, E_FILE_READ_ONLY);
        crate::archive::extract::tests_set_attributes(&p, 0x80);
    }

    #[test]
    fn a_damaged_block_is_not_repacked() {
        let t = TempDir::new("7w-damaged");
        let p = t.file("a.7z");
        let noise = noise(300_000);
        make(&p, &[&[("a", b"1"), ("b", &noise)]], &[], None, false);
        let mut bytes = std::fs::read(&p).unwrap();
        bytes[200_000] ^= 1;
        std::fs::write(&p, bytes).unwrap();
        // Even when the damage is in the file that goes.
        for name in ["a", "b"] {
            fails(&t, &p, &[delete(name)], None, E_DAMAGED);
        }
    }

    /// Bytes that do not compress.
    fn noise(n: usize) -> Vec<u8> {
        let mut x = 0x9E37_79B9_7F4A_7C15_u64;
        std::iter::repeat_with(|| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .take(n)
        .collect()
    }

    #[test]
    fn cancel_at_every_read_leaves_the_archive_as_it_was() {
        let t = TempDir::new("7w-cancel");
        let p = t.file("a.7z");
        let noise = noise(3 << 20);
        let blocks: [Files<'_>; 2] = [&[("a", b"1"), ("b", &noise)], &[("c", &noise)]];
        // Not compressed, for speed.
        make_at(&p, &blocks, &[], None, false, None);
        let before = std::fs::read(&p).unwrap();
        let mut cancelled = 0;
        loop {
            CHECKS.with_borrow(|c| {
                c.0.store(0, Ordering::Relaxed);
                c.1.store(cancelled, Ordering::Relaxed);
            });
            match go(&p, &[delete("a"), copy("c", "d")], None) {
                Ok(_) => break,
                Err(hr) => assert_eq!(hr, E_ABORTED),
            }
            assert!(before == std::fs::read(&p).unwrap());
            only(&t, &p);
            cancelled += 1;
        }
        assert!(cancelled > 5, "{cancelled}");
        assert_eq!(read(&p, None).len(), 3);
    }

    #[test]
    fn windows_reads_an_archive_without_attributes_that_got_a_file() {
        let t = TempDir::new("7w-noattr");
        let p = t.file("a.7z");
        let mut w = ArchiveWriter::create(&p).unwrap();
        let entries = ["a", "b"].map(ArchiveEntry::new_file);
        let data = [&b"1"[..], b"2"].map(SourceReader::new);
        w.push_archive_entries(entries.into(), data.into()).unwrap();
        w.finish().unwrap();
        let (_s, src) = source(b"new");
        go(&p, &[rename("a", "x")], None).unwrap();
        assert!(read(&p, None).iter().all(|e| !e.0.has_windows_attributes));
        go(&p, &[add("n", &src), mkdir("f")], None).unwrap();
        windows_tar_reads(&t, &p);
    }

    #[test]
    fn cancel_is_looked_at_while_a_well_packed_block_is_unpacked() {
        // A few reads of the old archive give megabytes of data.
        let t = TempDir::new("7w-zeros");
        let p = t.file("a.7z");
        let zeros = vec![0u8; 8 << 20];
        make(&p, &[&[("a", &zeros), ("b", b"1")]], &[], None, false);
        for name in ["b", "a"] {
            CHECKS.set(Checks::new((AtomicU64::new(0), AtomicU64::new(u64::MAX))));
            go(&p, &[delete(name)], None).unwrap();
            let checks = CHECKS.with_borrow(|c| c.0.load(Ordering::Relaxed));
            assert!(checks as usize >= zeros.len() / CHUNK, "{name}: {checks}");
            make(&p, &[&[("a", &zeros), ("b", b"1")]], &[], None, false);
        }
    }

    /// Changes the method of the first block to one that does not exist.
    fn unknown_method(p: &Path) {
        let mut b = std::fs::read(p).unwrap();
        let at = 32 + u64::from_le_bytes(b[12..20].try_into().unwrap()) as usize;
        assert_eq!(b[at], 1, "a header that is not packed");
        let lzma2 = b[at..]
            .windows(3)
            .position(|w| w == [0x21, 0x21, 1])
            .unwrap();
        b[at + lzma2 + 1] = 0x7E;
        let crc = |b: &[u8]| {
            let mut c = flate2::Crc::new();
            c.update(b);
            c.sum().to_le_bytes()
        };
        let sum = crc(&b[at..]);
        b[28..32].copy_from_slice(&sum);
        let sum = crc(&b[12..32]);
        b[8..12].copy_from_slice(&sum);
        std::fs::write(p, b).unwrap();
    }

    #[test]
    fn a_block_of_an_unknown_method_can_be_copied_but_not_repacked() {
        let t = TempDir::new("7w-method");
        let p = t.file("a.7z");
        make(&p, &[&[("a", b"1"), ("b", b"2")]], &[], None, false);
        unknown_method(&p);
        let block = packed(&p, None);
        let (_s, src) = source(b"new");
        fails(&t, &p, &[delete("a")], None, E_UNSUPPORTED);
        fails(&t, &p, &[copy("a", "c")], None, E_UNSUPPORTED);
        go(&p, &[mkdir("f"), rename("a", "x"), add("n", &src)], None).unwrap();
        assert_eq!(packed(&p, None)[0], block[0]);
        assert_eq!(top(&p, None), ["b", "f", "n", "x"]);
    }

    #[test]
    fn progress_counts_the_old_archive_and_the_new_files() {
        let t = TempDir::new("7w-count");
        let p = t.file("a.7z");
        let noise = noise(1 << 20);
        make(
            &p,
            &[&[("a", b"1"), ("b", &noise)], &[("c", &noise)]],
            &[],
            None,
            false,
        );
        let size: usize = packed(&p, None).iter().map(Vec::len).sum();
        let (_s, src) = source(&noise);
        let counters = Counters::default();
        let changes = [delete("a"), add("n", &src)];
        rewrite(&wpath(&p), &changes, None, &Control::default(), &counters).unwrap();
        let done = counters.bytes_done.load(Ordering::Relaxed) as usize;
        let least = size + noise.len();
        assert!(
            (least..least + 2 * PASS_BUFFER).contains(&done),
            "{done} {least}"
        );
    }

    /// Takes the checksum of the one file with `data` out of the header.
    fn without_crc(p: &Path, data: &[u8]) {
        let crc = |b: &[u8]| {
            let mut c = flate2::Crc::new();
            c.update(b);
            c.sum().to_le_bytes()
        };
        let mut b = std::fs::read(p).unwrap();
        let at = 32 + u64::from_le_bytes(b[12..20].try_into().unwrap()) as usize;
        assert_eq!(b[at], 1, "a header that is not packed");
        let record = [&[0x0A, 1][..], &crc(data)].concat();
        let found = b[at..].windows(6).position(|w| w == record).unwrap();
        b.drain(at + found..at + found + 6);
        let len = (b.len() - at) as u64;
        b[20..28].copy_from_slice(&len.to_le_bytes());
        let sum = crc(&b[at..]);
        b[28..32].copy_from_slice(&sum);
        let sum = crc(&b[12..32]);
        b[8..12].copy_from_slice(&sum);
        std::fs::write(p, b).unwrap();
    }

    #[test]
    fn a_password_nothing_can_check_changes_nothing() {
        let t = TempDir::new("7w-nocrc");
        let p = t.file("a.7z");
        let (_s, src) = source(b"new");
        let stored = |blocks: &[Files<'_>]| make_at(&p, blocks, &[], Some("k"), false, None);
        stored(&[&[("a", b"0123456789")]]);
        without_crc(&p, b"0123456789");
        for key in ["no", "k"] {
            let changes = [add("n", &src)];
            fails(
                &t,
                &p,
                &changes,
                Some(key),
                super::super::E_PASSWORD_UNCHECKED,
            );
        }
        // Such a block cannot be copied as it is, but it can go.
        go(&p, &[delete("a"), mkdir("f")], None).unwrap();
        assert_eq!(top(&p, None), ["f"]);

        // One file with a checksum can tell.
        stored(&[&[("a", b"0123456789"), ("b", &[7; 100])]]);
        without_crc_of_two(&p, b"0123456789", &[7; 100]);
        let wrong = E_WRONG_PASSWORD_OR_DAMAGED;
        fails(&t, &p, &[add("n", &src)], Some("no"), wrong);
        go(&p, &[add("n", &src)], Some("k")).unwrap();
    }

    /// As `without_crc` for the first of two files, the second keeping its checksum.
    fn without_crc_of_two(p: &Path, first: &[u8], second: &[u8]) {
        let crc = |b: &[u8]| {
            let mut c = flate2::Crc::new();
            c.update(b);
            c.sum().to_le_bytes()
        };
        let mut b = std::fs::read(p).unwrap();
        let at = 32 + u64::from_le_bytes(b[12..20].try_into().unwrap()) as usize;
        assert_eq!(b[at], 1, "a header that is not packed");
        let record = [&[0x0A, 1][..], &crc(first), &crc(second)].concat();
        let found = b[at..].windows(10).position(|w| w == record).unwrap();
        let new = [&[0x0A, 0, 0b0100_0000][..], &crc(second)].concat();
        b.splice(at + found..at + found + 10, new);
        let len = (b.len() - at) as u64;
        b[20..28].copy_from_slice(&len.to_le_bytes());
        let sum = crc(&b[at..]);
        b[28..32].copy_from_slice(&sum);
        let sum = crc(&b[12..32]);
        b[8..12].copy_from_slice(&sum);
        std::fs::write(p, b).unwrap();
    }
}
