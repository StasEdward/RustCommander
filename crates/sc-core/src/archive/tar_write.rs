//! Changing a tar, plain or compressed: a new archive is written next to the old one and
//! swapped in (see `swap`). Entries that no change reaches keep their header blocks and
//! data byte for byte; a renamed one keeps everything but its name. A compressed tar is
//! compressed anew as a whole.
//!
//! The old archive is read two or three times: its headers, to decide what becomes of every
//! entry; everything, to write the new one; and once more for copies made inside the
//! archive, which go to the end.

use super::change::{
    Change, Keys, Rewritten, added_bytes, refuse_clashes, refuse_taken, stored_folders,
    stored_name, time_or_now, upper,
};
use super::extract::{ArchiveHr, CHUNK};
use super::index::{Stored, shown_paths};
use super::pack::{PackItem, Sources, entry_header};
use super::streams::{Input, Output, XZ_THREADS, bzip2_level};
use super::swap::Rewrite;
use super::tar_raw::{
    Item, Kind, Owner, Skip, Walk, new_head, set_owner, with_link, with_name, write_hr,
};
use super::{E_DAMAGED, E_SOURCE_CHANGED, E_TRAILING_DATA, Format, io_hr};
use crate::copy::file::{Control, Counters, E_ABORTED};
use crate::path::WPath;
use std::collections::hash_map::Entry as Slot;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(test)]
thread_local! {
    /// Reads of the old archive so far, and the one that cancels.
    static CHECKS: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, u64::MAX)) };
}

/// The old archive's bytes, checking pause and cancel at every read.
struct Old<'a> {
    input: Input,
    ctl: &'a Control,
    /// Counts the bytes of the file used, when set.
    counters: Option<&'a Counters>,
    counted: u64,
}

impl Read for Old<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        #[cfg(test)]
        CHECKS.with(|c| {
            let (n, at) = c.get();
            c.set((n + 1, at));
            if n >= at {
                self.ctl.cancel();
            }
        });
        if self.ctl.is_cancelled() || !self.ctl.wait_if_paused() {
            return Err(std::io::Error::other(ArchiveHr(E_ABORTED)));
        }
        let n = self.input.read(buf)?;
        if let Some(c) = self.counters {
            let taken = self.input.taken();
            c.bytes_done
                .fetch_add(taken - self.counted, Ordering::Relaxed);
            self.counted = taken;
        }
        Ok(n)
    }
}

impl Skip for Old<'_> {
    fn skip(&mut self, n: u64) -> std::io::Result<bool> {
        self.input.skip(n)
    }
}

/// `file` from its start.
fn walk<'a>(
    file: &File,
    format: Format,
    ctl: &'a Control,
    counters: Option<&'a Counters>,
) -> Result<Walk<Old<'a>>, i32> {
    let mut file = file.try_clone().map_err(|e| io_hr(&e))?;
    file.seek(SeekFrom::Start(0)).map_err(|e| io_hr(&e))?;
    Ok(Walk::new(Old {
        input: Input::open(file, format),
        ctl,
        counters,
        counted: 0,
    }))
}

/// First of the characters that stand for bytes that are not UTF-8 (`text_of`): private
/// ones, which no name that a user types has.
const ESCAPE: u32 = 0x10_FF00;

/// A stored name as text that `bytes_of` turns back into the same bytes.
fn text_of(name: &[u8]) -> String {
    let mut out = String::with_capacity(name.len());
    for chunk in name.utf8_chunks() {
        out.push_str(chunk.valid());
        out.extend(
            chunk
                .invalid()
                .iter()
                .filter_map(|&b| char::from_u32(ESCAPE + u32::from(b))),
        );
    }
    out
}

fn bytes_of(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for c in text.chars() {
        match u32::from(c).checked_sub(ESCAPE).map(u8::try_from) {
            Some(Ok(b)) => out.push(b),
            _ => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    out
}

/// What the first pass keeps of an entry.
struct Entry {
    name: Vec<u8>,
    link: Vec<u8>,
    kind: Kind,
}

/// What becomes of an entry.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Fate {
    Drop,
    /// Written in its place: under a new name, with a new link target, or as it was.
    Keep {
        name: Option<Vec<u8>>,
        link: Option<Vec<u8>>,
    },
}

/// Copies of one entry made inside the archive.
struct Copies {
    names: Vec<Vec<u8>>,
    /// For a hard link: the name of the file it shares.
    link: Option<Vec<u8>>,
}

/// The decisions of the first pass.
struct Plan {
    fates: Vec<Fate>,
    copies: HashMap<usize, Copies>,
    folders: HashMap<String, String>,
    kept: Vec<String>,
    /// Folders to add that are there already.
    there: HashSet<String>,
    /// Entries a new file takes the place of → that file's name (upper-cased): it keeps
    /// their mode and owner.
    replaced: HashMap<usize, String>,
}

/// The file or link of an earlier entry that each hard link names: the entry named, and
/// the one that holds the data. The last one before it counts, as when extracting.
fn link_targets(entries: &[Entry]) -> HashMap<usize, (usize, usize)> {
    // By name as stored first, then ignoring case, as the listing resolves them.
    let exact = |n: &[u8]| super::names::normalize(&text_of(n)).map(|c| c.join("\\"));
    let mut seen: HashMap<String, (usize, usize)> = HashMap::new();
    let mut seen_upper: HashMap<String, (usize, usize)> = HashMap::new();
    let mut out = HashMap::new();
    if !entries.iter().any(|e| e.kind == Kind::HardLink) {
        return out;
    }
    for (i, e) in entries.iter().enumerate() {
        let mut root = i;
        if e.kind == Kind::HardLink {
            let found = exact(&e.link).and_then(|k| {
                seen.get(&k)
                    .or_else(|| seen_upper.get(&k.to_uppercase()))
                    .copied()
            });
            let Some((named, r)) = found else { continue };
            out.insert(i, (named, r));
            root = r;
        } else if matches!(e.kind, Kind::Dir | Kind::Global) {
            continue;
        }
        if let Some(k) = exact(&e.name) {
            seen_upper.insert(k.to_uppercase(), (i, root));
            seen.insert(k, (i, root));
        }
    }
    out
}

fn plan(entries: &[Entry], changes: &[Change]) -> Result<Plan, i32> {
    let keys = Keys::new(changes);
    let kind = |k| match k {
        Kind::Dir => Stored::Dir,
        Kind::Special => Stored::Special,
        _ => Stored::File,
    };
    // A global header has no name of its own: "" is never shown.
    let listed: Vec<(String, Stored)> = entries
        .iter()
        .map(|e| {
            let name = match e.kind {
                Kind::Global => String::new(),
                _ => String::from_utf8_lossy(&e.name).into_owned(),
            };
            (name, kind(e.kind))
        })
        .collect();
    refuse_clashes(&listed, &keys)?;
    let shown = shown_paths(&listed);
    drop(listed);
    let stored: Vec<(String, Stored)> = entries
        .iter()
        .map(|e| (text_of(&e.name), kind(e.kind)))
        .collect();
    let folders = stored_folders(&stored, &shown);

    // Special entries that stay in a deleted folder, and the folders that hold them.
    let mut kept = Vec::new();
    let mut held: HashSet<&str> = HashSet::new();
    for (i, e) in entries.iter().enumerate() {
        let Some(n) = shown[i].as_deref() else {
            continue;
        };
        if e.kind == Kind::Special && keys.dropped(n, false) && !keys.dropped(n, true) {
            held.extend(n.match_indices('\\').map(|(at, _)| &n[..at]));
            if let Some(c) = super::names::normalize(&String::from_utf8_lossy(&e.name)) {
                kept.push(c.join("\\"));
            }
        }
    }

    let mut fates: Vec<Fate> = Vec::with_capacity(entries.len());
    let mut copies = HashMap::new();
    for (i, e) in entries.iter().enumerate() {
        let n = shown[i].as_deref();
        let stays = |n: &str| e.kind == Kind::Dir && held.contains(n);
        if n.is_some_and(|n| keys.dropped(n, e.kind == Kind::Special) && !stays(n)) {
            fates.push(Fate::Drop);
            continue;
        }
        let name = n
            .and_then(|n| keys.renamed(n, &stored[i].0, &folders))
            .map(|new| bytes_of(&new))
            .filter(|new| *new != e.name);
        fates.push(Fate::Keep { name, link: None });
        let to = n.map_or_else(Vec::new, |n| keys.copies(n, &stored[i].0, &folders));
        if !to.is_empty() {
            let to: Vec<Vec<u8>> = to.iter().map(|c| bytes_of(c)).collect();
            copies.insert(
                i,
                Copies {
                    names: to,
                    link: None,
                },
            );
        }
    }

    // Hard links: a file that goes leaves its data to its first remaining link, and the
    // links of a file that got a new name follow it.
    let links = link_targets(entries);
    let mut in_order: Vec<(usize, usize, usize)> =
        links.iter().map(|(&i, &(n, r))| (i, n, r)).collect();
    in_order.sort_unstable();
    let new_name = |fates: &[Fate], i: usize| match &fates[i] {
        Fate::Keep {
            name: Some(name), ..
        } => name.clone(),
        _ => entries[i].name.clone(),
    };
    // Root → the name its data has in the new archive.
    let mut holder: HashMap<usize, Vec<u8>> = HashMap::new();
    let mut moved: HashSet<usize> = HashSet::new();
    let was_dropped: Vec<bool> = fates.iter().map(|f| *f == Fate::Drop).collect();
    for &(i, named, root) in &in_order {
        if was_dropped[i] {
            continue;
        }
        let holds = match holder.entry(root) {
            Slot::Occupied(o) => o.into_mut(),
            Slot::Vacant(v) if fates[root] == Fate::Drop => {
                // This link becomes the file, in the file's place.
                let name = new_name(&fates, i);

                fates[root] = Fate::Keep {
                    name: (name != entries[root].name).then(|| name.clone()),
                    link: None,
                };
                fates[i] = Fate::Drop;
                moved.insert(root);
                v.insert(name)
            }
            Slot::Vacant(v) => v.insert(new_name(&fates, root)),
        };
        if let Some(c) = copies.get_mut(&i) {
            c.link = Some(holds.clone());
        }
        let named_changed = was_dropped[named]
            || moved.contains(&root)
            || matches!(&fates[named], Fate::Keep { name: Some(_), .. });
        if named_changed && let Fate::Keep { link, .. } = &mut fates[i] {
            *link = Some(holds.clone());
        }
    }
    let folder = |i: usize| entries[i].kind == Kind::Dir;
    let moved = fates.iter().enumerate().filter_map(|(i, f)| match f {
        Fate::Keep { name: Some(n), .. } => Some((text_of(n), folder(i))),
        _ => None,
    });
    let copied = copies.iter().flat_map(|(&i, c): (&usize, &Copies)| {
        c.names.iter().map(move |n| (text_of(n), folder(i)))
    });
    let stay = fates.iter().enumerate().filter_map(|(i, f)| match f {
        Fate::Keep { name: None, .. } => Some((shown[i].as_deref()?, &*stored[i].0, folder(i))),
        _ => None,
    });
    let there = refuse_taken(changes, &folders, moved.chain(copied), stay)?;
    let replaced = entries
        .iter()
        .zip(&shown)
        .enumerate()
        .filter(|(_, (e, _))| matches!(e.kind, Kind::File | Kind::HardLink))
        .filter_map(|(i, (_, n))| Some((i, n.clone().filter(|n| keys.replaced(n))?)))
        .collect();
    Ok(Plan {
        there,
        replaced,
        fates,
        copies,
        folders,
        kept,
    })
}

/// The first pass: every entry's name, link and kind; `E_TRAILING_DATA` for an archive
/// with something behind its end.
fn read_entries(file: &File, format: Format, ctl: &Control) -> Result<Vec<Entry>, i32> {
    let mut w = walk(file, format, ctl, None)?;
    let mut out = Vec::new();
    while let Some(Item {
        name, link, kind, ..
    }) = w.next()?
    {
        out.push(Entry { name, link, kind });
    }
    if w.finish()?.input.trailing() {
        return Err(E_TRAILING_DATA);
    }
    Ok(out)
}

/// The level the new archive is compressed with; None: a plain tar.
fn level_of(file: &File, format: Format) -> Result<Option<u32>, i32> {
    Ok(match format {
        Format::TarGz | Format::TarXz => Some(6),
        Format::TarBz2 => {
            let mut head = [0u8; 4];
            let mut f = file;
            f.seek(SeekFrom::Start(0)).map_err(|e| io_hr(&e))?;
            let n = f.read(&mut head).map_err(|e| io_hr(&e))?;
            Some(bzip2_level(&head[..n]))
        }
        _ => None,
    })
}

/// Rewrites the tar `archive` with `changes`. The caller holds the archive's write gate
/// and has settled conflicts.
pub(crate) fn rewrite(
    archive: &WPath,
    format: Format,
    changes: &[Change],
    ctl: &Control,
    counters: &Counters,
) -> Result<Rewritten, i32> {
    if ctl.is_cancelled() {
        return Err(E_ABORTED);
    }
    let (mut rw, file) = Rewrite::begin(archive, added_bytes(changes)?)?;
    let entries = read_entries(&file, format, ctl)?;
    let mut plan = plan(&entries, changes)?;
    drop(entries);
    let level = level_of(&file, format)?;
    let new = BufWriter::with_capacity(CHUNK, rw.create_temp()?);
    let mut out = Output::new(new, format, level, XZ_THREADS).map_err(|e| write_hr(&e))?;

    let mut w = walk(&file, format, ctl, Some(counters))?;
    let mut fates = std::mem::take(&mut plan.fates).into_iter();
    let mut owners: HashMap<String, Owner> = HashMap::new();
    let mut at = 0;
    while let Some(item) = w.next()? {
        if let Some(name) = plan.replaced.remove(&at) {
            owners.insert(name, item.owner());
        }
        at += 1;
        // The file is closed to writers: there are as many entries as before.
        let Fate::Keep { name, link } = fates.next().ok_or(E_DAMAGED)? else {
            continue;
        };
        write_item(&mut w, item, name.as_deref(), link.as_deref(), &mut out)?;
    }
    drop(w);
    add_new(
        changes,
        &plan.folders,
        &plan.there,
        &owners,
        ctl,
        counters,
        &mut out,
    )?;
    // The data can be read only once a pass: one copy of each entry in each.
    while !plan.copies.is_empty() {
        let mut w = walk(&file, format, ctl, None)?;
        let mut at = 0;
        while let Some(item) = w.next()? {
            if let Some(c) = plan.copies.get_mut(&at) {
                let name = c.names.remove(0);
                write_item(&mut w, item, Some(&name), c.link.as_deref(), &mut out)?;
                if c.names.is_empty() {
                    plan.copies.remove(&at);
                }
            }
            at += 1;
            if plan.copies.is_empty() {
                break;
            }
        }
    }
    out.write_all(&[0; 1024]).map_err(|e| write_hr(&e))?;
    let new = out.finish().map_err(|e| write_hr(&e))?;
    let new = new.into_inner().map_err(|e| io_hr(e.error()))?;
    if ctl.is_cancelled() {
        return Err(E_ABORTED);
    }
    drop(file);
    rw.commit(new)?;
    Ok(Rewritten { kept: plan.kept })
}

fn write_item(
    w: &mut Walk<Old<'_>>,
    mut item: Item,
    name: Option<&[u8]>,
    link: Option<&[u8]>,
    out: &mut Output,
) -> Result<(), i32> {
    if let Some(name) = name {
        item.head = with_name(&item, name);
    }
    if let Some(link) = link {
        item.head = with_link(&item, link);
    }
    out.write_all(&item.head).map_err(|e| write_hr(&e))?;
    w.copy_data(out)
}

/// The new folders and files, after the old entries.
fn add_new(
    changes: &[Change],
    folders: &HashMap<String, String>,
    there: &HashSet<String>,
    owners: &HashMap<String, Owner>,
    ctl: &Control,
    counters: &Counters,
    out: &mut Output,
) -> Result<(), i32> {
    let failed_on = std::cell::RefCell::new(None);
    let files_done = AtomicU64::new(0);
    let sources = Sources {
        ctl,
        counters,
        failed_on: &failed_on,
        files_done: &files_done,
    };
    let mut buf = vec![0u8; CHUNK];
    for c in changes {
        let item = match c {
            Change::AddDir { inner } if there.contains(&upper(inner)) => continue,
            Change::AddDir { inner } => PackItem {
                source: None,
                inner: format!("{}/", stored_name(inner, folders)),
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
                size: std::fs::metadata(super::swap::extended(source))
                    .map_err(|e| io_hr(&e))?
                    .len(),
                mtime: time_or_now(*mtime),
                attrs: *attrs,
            },
            _ => continue,
        };
        let mut header = entry_header(&item);
        let owner = match c {
            Change::AddFile { inner, .. } => owners.get(&upper(inner)),
            _ => None,
        };
        let new = Owner::default();
        set_owner(&mut header, owner.unwrap_or(&new), item.attrs & 1 != 0);
        let head = new_head(&header, &bytes_of(&item.inner));
        out.write_all(&head).map_err(|e| write_hr(&e))?;
        let Some(source) = &item.source else {
            continue;
        };
        // The header promised `size` bytes: a file that grew is cut there, one that shrank
        // fails the change.
        let mut data = sources.reader(source, item.size, true);
        let mut left = item.size;
        while left > 0 {
            let want = left.min(CHUNK as u64) as usize;
            match data.read(&mut buf[..want]) {
                Ok(0) => return Err(E_SOURCE_CHANGED),
                Ok(n) => {
                    out.write_all(&buf[..n]).map_err(|e| write_hr(&e))?;
                    left -= n as u64;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(sources.hr(&e)),
            }
        }
        let pad = (item.size.div_ceil(512) * 512 - item.size) as usize;
        out.write_all(&[0; 512][..pad]).map_err(|e| write_hr(&e))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::E_DUPLICATE_NAMES;
    use super::super::tar_raw::tests::{end, global, header, items, pax, raw};
    use super::*;
    use crate::archive::index::tests::{TempDir, wpath};
    use crate::archive::index::{ArchiveIndex, build_index};
    use std::sync::atomic::AtomicBool;
    use tar::EntryType as T;

    const FORMATS: [Format; 4] = [Format::Tar, Format::TarGz, Format::TarBz2, Format::TarXz];

    fn name_of(format: Format) -> &'static str {
        match format {
            Format::TarGz => "a.tar.gz",
            Format::TarBz2 => "a.tar.bz2",
            Format::TarXz => "a.tar.xz",
            _ => "a.tar",
        }
    }

    fn packed(tar: &[u8], format: Format) -> Vec<u8> {
        match format {
            Format::Tar => tar.to_vec(),
            f => crate::archive::streams::tests::packed(tar, f),
        }
    }

    fn unpacked(p: &std::path::Path, format: Format) -> Vec<u8> {
        let mut v = Vec::new();
        let mut i = Input::open(File::open(p).unwrap(), format);
        i.read_to_end(&mut v).unwrap();
        assert!(!i.trailing());
        v
    }

    fn go(p: &std::path::Path, format: Format, changes: &[Change]) -> Result<Rewritten, i32> {
        rewrite(
            &wpath(p),
            format,
            changes,
            &Control::default(),
            &Counters::default(),
        )
    }

    /// Runs `changes` on `tar` in every format; the tar that came out of each.
    fn each_format(what: &str, tar: &[u8], changes: &[Change]) -> Vec<Vec<u8>> {
        FORMATS
            .iter()
            .map(|&f| {
                let t = TempDir::new(&format!("tw-{what}-{f:?}"));
                let p = t.file(name_of(f));
                std::fs::write(&p, packed(tar, f)).unwrap();
                go(&p, f, changes).unwrap_or_else(|e| panic!("{f:?}: {e:x}"));
                only(&t, &p);
                let ix = index(&p);
                assert_eq!(ix.format, f);
                let out = unpacked(&p, f);
                windows_tar_reads(&t, &p, &out);
                out
            })
            .collect()
    }

    fn index(p: &std::path::Path) -> ArchiveIndex {
        build_index(&wpath(p), None, &AtomicBool::new(false)).unwrap()
    }

    /// The folder holds nothing but the archive (and the folder of sources).
    fn only(t: &TempDir, p: &std::path::Path) {
        let left: Vec<_> = std::fs::read_dir(&t.0)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|e| e != p)
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    /// Windows' own tar lists every entry and unpacks every file.
    /// It cannot list a name that the system's ANSI code page has no letters for (a Russian one
    /// on an English Windows): such entries, and nothing else, may be missing.
    fn windows_tar_reads(t: &TempDir, p: &std::path::Path, tar: &[u8]) {
        let exe = r"C:\Windows\System32\tar.exe";
        let run = |args: &[&str]| {
            let o = std::process::Command::new(exe)
                .args(args)
                .arg(p)
                .current_dir(&t.0)
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&o.stderr).into_owned();
            let unreadable = said.matches("empty or unreadable filename").count();
            let told = said.lines().filter(|l| !l.contains("Error exit delayed"));
            assert!(
                o.status.success() || (unreadable > 0 && told.count() == unreadable),
                "{args:?}: {said}"
            );
            (
                String::from_utf8_lossy(&o.stdout).lines().count(),
                unreadable,
            )
        };
        let entries = items(tar);
        let shown = entries.iter().filter(|(i, _)| i.kind != Kind::Global);
        let (listed, unreadable) = run(&["-tf"]);
        let foreign = entries.iter().filter(|(i, _)| !i.name.is_ascii());
        assert!(unreadable <= foreign.count());
        assert_eq!(listed + unreadable, shown.count());
        // Unpacking makes no FIFOs or links on Windows: only for plain contents.
        if entries
            .iter()
            .any(|(i, _)| !matches!(i.kind, Kind::File | Kind::Dir) || !i.name.is_ascii())
        {
            return;
        }
        assert_eq!(run(&["-xf"]).1, 0);
        for (k, (i, data)) in entries.iter().enumerate() {
            if entries[k + 1..]
                .iter()
                .any(|(later, _)| later.name == i.name)
            {
                continue; // unpacked over
            }
            let path =
                t.0.join(String::from_utf8_lossy(&i.name).replace('/', "\\"));
            if i.kind == Kind::File {
                let got = std::fs::read(&path).unwrap();
                assert_eq!(got, data[..got.len()]);
                assert!(data.len() - got.len() < 512);
            } else {
                assert!(path.is_dir());
            }
        }
    }

    fn source(name: &str, data: &[u8]) -> (TempDir, WPath) {
        let t = TempDir::new(&format!("tw-src-{name}"));
        let p = t.file(name);
        std::fs::write(&p, data).unwrap();
        let w = wpath(&p);
        (t, w)
    }

    fn add(inner: &str, source: &WPath) -> Change {
        Change::AddFile {
            inner: inner.into(),
            source: source.clone(),
            mtime: 133_000_000_000_000_000,
            attrs: 0x1,
        }
    }

    fn delete(inner: &str) -> Change {
        Change::Delete {
            inner: inner.into(),
        }
    }

    fn delete_tree(inner: &str, keep_special: bool) -> Change {
        Change::DeleteTree {
            inner: inner.into(),
            keep_special,
        }
    }

    fn rename(from: &str, to: &str) -> Change {
        Change::Rename {
            from: from.into(),
            to: to.into(),
        }
    }

    fn rename_tree(from: &str, to: &str) -> Change {
        Change::RenameTree {
            from: from.into(),
            to: to.into(),
        }
    }

    fn file(name: &str, data: &[u8]) -> Vec<u8> {
        raw(header(T::Regular, "ustar", data.len() as u64), name, data)
    }

    fn dir(name: &str) -> Vec<u8> {
        raw(header(T::Directory, "ustar", 0), name, &[])
    }

    fn link(kind: T, name: &str, target: &str) -> Vec<u8> {
        let mut h = header(kind, "ustar", 0);
        h.set_link_name_literal(target).unwrap();
        raw(h, name, &[])
    }

    fn tar_of(parts: &[Vec<u8>]) -> Vec<u8> {
        [parts.concat(), end()].concat()
    }

    /// `name`, `name -> target` or `name = contents` of every entry.
    fn told(tar: &[u8]) -> Vec<String> {
        items(tar)
            .into_iter()
            .map(|(i, d)| {
                let name = String::from_utf8_lossy(&i.name).into_owned();
                let link = String::from_utf8_lossy(&i.link).into_owned();
                match i.kind {
                    Kind::File => {
                        let text = String::from_utf8_lossy(&d);
                        format!("{name} = {}", text.trim_end_matches('\0'))
                    }
                    Kind::HardLink => format!("{name} => {link}"),
                    Kind::Symlink => format!("{name} -> {link}"),
                    Kind::Global => "global".into(),
                    _ => name,
                }
            })
            .collect()
    }

    fn sample() -> Vec<u8> {
        tar_of(&[
            dir("d/"),
            file("d/a.txt", b"aa"),
            file("d/b.txt", b"bb"),
            file("c.txt", b"cc"),
            file("z.txt", b"zz"),
        ])
    }

    #[test]
    fn add_replace_delete_rename_copy() {
        let (_t, src) = source("new.txt", b"new data");
        let changes = [
            add("d\\new.txt", &src),
            add("c.txt", &src),
            Change::AddDir {
                inner: "d\\sub".into(),
            },
            delete("d\\b.txt"),
            rename("z.txt", "d\\y.txt"),
            Change::Copy {
                from: "d\\a.txt".into(),
                to: "copy.txt".into(),
            },
            Change::Copy {
                from: "d\\a.txt".into(),
                to: "copy2.txt".into(),
            },
        ];
        for tar in each_format("all", &sample(), &changes) {
            assert_eq!(
                told(&tar),
                [
                    "d/",
                    "d/a.txt = aa",
                    "d/y.txt = zz",
                    "d/new.txt = new data",
                    "c.txt = new data",
                    "d/sub/",
                    "copy.txt = aa",
                    "copy2.txt = aa",
                ]
            );
            let mut a = tar::Archive::new(&tar[..]);
            let e = a.entries().unwrap().nth(3).unwrap().unwrap();
            let h = e.header();
            assert_eq!(h.mode().unwrap(), 0o444, "a read-only source");
            assert_eq!(h.mtime().unwrap(), 13_300_000_000 - 11_644_473_600);
        }
    }

    #[test]
    fn copy_tree_copies_everything_below() {
        let c = [Change::CopyTree {
            from: "d".into(),
            to: "e\\d".into(),
        }];
        for tar in each_format("copytree", &sample(), &c) {
            assert_eq!(
                told(&tar)[5..],
                ["e/d/", "e/d/a.txt = aa", "e/d/b.txt = bb"]
            );
        }
    }

    #[test]
    fn untouched_entries_keep_their_blocks() {
        let long = "n".repeat(150);
        let mut b = tar::Builder::new(Vec::new());
        b.append_data(&mut header(T::Regular, "gnu", 3), &long, &b"abc"[..])
            .unwrap();
        let mut gnu = b.into_inner().unwrap();
        gnu.truncate(gnu.len() - 1024);
        let tar = tar_of(&[
            gnu,
            pax(&[("path", "Привет.txt"), ("mtime", "1.25")]),
            file("short", b"hello"),
            file("c.txt", b"cc"),
        ]);
        let before = items(&tar);
        for out in each_format("raw", &tar, &[rename("c.txt", "d.txt")]) {
            let after = items(&out);
            assert_eq!(after[..2], before[..2]);
            assert_eq!(after[2].0.name, b"d.txt");
        }
    }

    /// No ANSI code page of Windows has all of these letters.
    #[test]
    fn a_name_outside_the_code_page() {
        let tar = tar_of(&[file("a.txt", b"aa"), file("b.txt", b"bb")]);
        for out in each_format("page", &tar, &[rename("a.txt", "ж日é.txt")]) {
            assert_eq!(told(&out), ["ж日é.txt = aa", "b.txt = bb"]);
        }
    }

    #[test]
    fn metadata_survives_a_rename() {
        let tar = tar_of(&[pax(&[("SCHILY.xattr.user.k", "v")]), file("a.txt", b"aa")]);
        let long = format!("{}.txt", "ж".repeat(80));
        for out in each_format("meta", &tar, &[rename("a.txt", &long)]) {
            let mut a = tar::Archive::new(&out[..]);
            let mut e = a.entries().unwrap().next().unwrap().unwrap();
            assert_eq!(e.path_bytes(), long.as_bytes());
            let xattr = e
                .pax_extensions()
                .unwrap()
                .unwrap()
                .map(|r| r.unwrap())
                .find(|r| r.key() == Ok("SCHILY.xattr.user.k"))
                .map(|r| r.value().unwrap().to_string());
            assert_eq!(xattr.as_deref(), Some("v"));
            let h = e.header();
            assert_eq!(h.mode().unwrap(), 0o755);
            assert_eq!(h.uid().unwrap(), 1000);
            assert_eq!(h.username().unwrap(), Some("stas"));
            assert_eq!(h.mtime().unwrap(), 1_700_000_123);
        }
    }

    #[test]
    fn dot_slash_names() {
        let tar = tar_of(&[
            dir("./"),
            dir("./d/"),
            file("./d/a.txt", b"aa"),
            file("./d/b.txt", b"bb"),
            link(T::Link, "./l", "./d/a.txt"),
            file("./out.txt", b"oo"),
        ]);
        for out in each_format("dot", &tar, &[rename_tree("d", "e")]) {
            assert_eq!(
                told(&out),
                [
                    "./",
                    "e/",
                    "e/a.txt = aa",
                    "e/b.txt = bb",
                    "./l => e/a.txt",
                    "./out.txt = oo"
                ]
            );
        }
        for out in each_format("dot2", &tar, &[delete("d\\b.txt")]) {
            assert_eq!(told(&out).len(), 5);
        }
    }

    fn linked() -> Vec<u8> {
        tar_of(&[
            file("a", b"data"),
            file("x", b"xx"),
            link(T::Link, "l1", "a"),
            link(T::Link, "l2", "a"),
            link(T::Link, "l3", "l1"),
        ])
    }

    #[test]
    fn deleting_a_hard_link_target_moves_its_data() {
        for out in each_format("hl-del", &linked(), &[delete("a")]) {
            assert_eq!(told(&out), ["l1 = data", "x = xx", "l2 => l1", "l3 => l1"]);
        }
        // The first link goes too.
        for out in each_format("hl-del2", &linked(), &[delete("a"), delete("l1")]) {
            assert_eq!(told(&out), ["l2 = data", "x = xx", "l3 => l2"]);
        }
        // Only the link that another one names.
        for out in each_format("hl-del3", &linked(), &[delete("l1")]) {
            assert_eq!(told(&out), ["a = data", "x = xx", "l2 => a", "l3 => a"]);
        }
        let all = [delete("a"), delete("l1"), delete("l2"), delete("l3")];
        for out in each_format("hl-del4", &linked(), &all) {
            assert_eq!(told(&out), ["x = xx"]);
        }
    }

    #[test]
    fn replacing_a_hard_link_target_keeps_the_links_data() {
        let (_t, src) = source("r.txt", b"replaced");
        for out in each_format("hl-rep", &linked(), &[add("a", &src)]) {
            assert_eq!(
                told(&out),
                [
                    "l1 = data",
                    "x = xx",
                    "l2 => l1",
                    "l3 => l1",
                    "a = replaced"
                ]
            );
        }
    }

    #[test]
    fn renaming_a_target_updates_its_links() {
        for out in each_format("hl-ren", &linked(), &[rename("a", "b")]) {
            assert_eq!(
                told(&out),
                ["b = data", "x = xx", "l1 => b", "l2 => b", "l3 => l1"]
            );
        }
        // Renamed over: the target goes, the link that replaces it becomes the file.
        for out in each_format("hl-ren2", &linked(), &[delete("a"), rename("l2", "a")]) {
            let told = told(&out);
            assert_eq!(told, ["l1 = data", "x = xx", "a => l1", "l3 => l1"]);
        }
    }

    #[test]
    fn a_copied_hard_link_follows_its_file() {
        let copy = Change::Copy {
            from: "l2".into(),
            to: "c".into(),
        };
        for out in each_format("hl-copy", &linked(), &[delete("a"), copy]) {
            assert_eq!(
                told(&out),
                ["l1 = data", "x = xx", "l2 => l1", "l3 => l1", "c => l1"]
            );
        }
    }

    #[test]
    fn names_that_are_not_utf8_keep_their_bytes() {
        let mut h = header(T::Regular, "ustar", 1);
        h.as_old_mut().name[..8].copy_from_slice(b"d/\xEF\xF0\xE8.tx");
        h.set_cksum();
        let mut b = h.as_bytes().to_vec();
        b.extend([b'x'; 1]);
        b.resize(1024, 0);
        let tar = tar_of(&[b, file("d/plain", b"p")]);
        let t = TempDir::new("tw-bytes");
        let p = t.file("a.tar");
        std::fs::write(&p, &tar).unwrap();
        go(&p, Format::Tar, &[rename_tree("d", "Папка")]).unwrap();
        let names: Vec<_> = items(&unpacked(&p, Format::Tar))
            .into_iter()
            .map(|(i, _)| i.name)
            .collect();
        let want = ["Папка/".as_bytes(), b"\xEF\xF0\xE8.tx"].concat();
        assert_eq!(names, [want, "Папка/plain".as_bytes().to_vec()]);
        assert_eq!(bytes_of(&text_of(b"a\xFF\xC3\x28")), b"a\xFF\xC3\x28");
    }

    #[test]
    fn a_global_header_survives() {
        let tar = tar_of(&[global(), file("a", b"a"), file("b", b"b")]);
        let (_t, src) = source("g.txt", b"g");
        for out in each_format("global", &tar, &[delete("a"), add("n", &src)]) {
            assert_eq!(told(&out), ["global", "b = b", "n = g"]);
        }
    }

    fn with_fifo() -> Vec<u8> {
        tar_of(&[
            dir("d/"),
            dir("d/s/"),
            raw(header(T::Fifo, "ustar", 0), "d/s/Pipe", &[]),
            file("d/a", b"a"),
            dir("d/e/"),
            file("x", b"x"),
        ])
    }

    #[test]
    fn specials_go_with_a_deleted_folder() {
        for out in each_format("sp", &with_fifo(), &[delete_tree("d", false)]) {
            assert_eq!(told(&out), ["x = x"]);
        }
        for out in each_format("sp-ren", &with_fifo(), &[rename_tree("d", "n")]) {
            assert_eq!(told(&out)[2], "n/s/Pipe");
        }
    }

    #[test]
    fn keep_special_leaves_them_and_reports() {
        let t = TempDir::new("tw-keep");
        let p = t.file("a.tar");
        std::fs::write(&p, with_fifo()).unwrap();
        let got = go(&p, Format::Tar, &[delete_tree("d", true)]).unwrap();
        assert_eq!(got.kept, ["d\\s\\Pipe"]);
        assert_eq!(
            told(&unpacked(&p, Format::Tar)),
            ["d/", "d/s/", "d/s/Pipe", "x = x"]
        );
    }

    #[test]
    fn the_last_entry_leaves_an_empty_tar() {
        let tar = tar_of(&[file("a", b"a")]);
        for f in FORMATS {
            let t = TempDir::new(&format!("tw-empty-{f:?}"));
            let p = t.file(name_of(f));
            std::fs::write(&p, packed(&tar, f)).unwrap();
            go(&p, f, &[delete("a")]).unwrap();
            let ix = index(&p);
            assert_eq!((ix.format, ix.entry_count()), (f, 0));
            // And takes files again, as does a file of no bytes.
            let (_s, src) = source(&format!("e{f:?}"), b"back");
            go(&p, f, &[add("b", &src)]).unwrap();
            assert_eq!(told(&unpacked(&p, f)), ["b = back"]);
            std::fs::write(&p, b"").unwrap();
            go(&p, f, &[add("b", &src)]).unwrap();
            assert_eq!(told(&unpacked(&p, f)), ["b = back"]);
        }
    }

    #[test]
    fn bzip2_keeps_its_level() {
        let t = TempDir::new("tw-bz");
        let p = t.file("a.tar.bz2");
        let out = BufWriter::new(File::create(&p).unwrap());
        let mut out = Output::new(out, Format::TarBz2, Some(1), 1).unwrap();
        out.write_all(&sample()).unwrap();
        out.finish().unwrap().flush().unwrap();
        go(&p, Format::TarBz2, &[delete("c.txt")]).unwrap();
        assert!(std::fs::read(&p).unwrap().starts_with(b"BZh1"));
    }

    #[test]
    fn several_streams_become_one_whole_tar() {
        let tar = sample();
        for f in crate::archive::streams::tests::COMPRESSED {
            let t = TempDir::new(&format!("tw-multi-{f:?}"));
            let p = t.file(name_of(f));
            let two = [packed(&tar[..1500], f), packed(&tar[1500..], f)].concat();
            std::fs::write(&p, two).unwrap();
            go(&p, f, &[delete("c.txt")]).unwrap();
            assert_eq!(told(&unpacked(&p, f)).len(), 4, "{f:?}");
        }
    }

    /// `changes` on the file `bytes` fail with `want` and leave it and its folder alone.
    fn refused(what: &str, format: Format, bytes: &[u8], changes: &[Change], want: i32) {
        let t = TempDir::new(&format!("tw-no-{what}-{format:?}"));
        let p = t.file(name_of(format));
        std::fs::write(&p, bytes).unwrap();
        let got = go(&p, format, changes);
        assert_eq!(got, Err(want), "{what} {format:?}");
        assert!(std::fs::read(&p).unwrap() == bytes, "{what} {format:?}");
        only(&t, &p);
    }

    #[test]
    fn refusals_leave_the_archive_alone() {
        let missing = wpath(std::path::Path::new(r"C:\no such folder\x.txt"));
        for f in FORMATS {
            let ok = packed(&sample(), f);
            let del = [delete("c.txt")];
            let junk = [&sample()[..], b"junk"].concat();
            refused("junk", f, &packed(&junk, f), &del, E_TRAILING_DATA);
            let two = [sample(), sample()].concat();
            refused("two", f, &packed(&two, f), &del, E_TRAILING_DATA);
            if f != Format::Tar {
                let after = [&ok[..], b"signature"].concat();
                refused("after", f, &after, &del, E_TRAILING_DATA);
            }
            let cut = &sample()[..1024 + 100];
            refused("cut", f, &packed(cut, f), &del, E_DAMAGED);
            if f != Format::Tar {
                refused("cut stream", f, &ok[..ok.len() - 12], &del, E_DAMAGED);
            }
            refused(
                "source",
                f,
                &ok,
                &[add("n", &missing)],
                0x8007_0003_u32 as i32,
            );
            let twice = tar_of(&[file("a", b"1"), file("A", b"2"), file("c", b"3")]);
            for c in [delete("a"), rename("a", "b"), delete_tree("a", false)] {
                refused("twice", f, &packed(&twice, f), &[c], E_DUPLICATE_NAMES);
            }
        }
    }

    #[test]
    fn duplicates_that_are_not_touched_stay() {
        let twice = tar_of(&[file("a", b"1"), file("a", b"2"), file("c", b"3")]);
        for out in each_format("dup", &twice, &[delete("c")]) {
            assert_eq!(told(&out), ["a = 1", "a = 2"]);
        }
        // Several headers of one folder are one folder.
        let dirs = tar_of(&[dir("d/"), file("d/a", b"1"), dir("d/"), file("x", b"x")]);
        for out in each_format("dirs", &dirs, &[delete_tree("d", false)]) {
            assert_eq!(told(&out), ["x = x"]);
        }
    }

    #[test]
    fn a_read_only_file_is_refused() {
        let t = TempDir::new("tw-ro");
        let p = t.file("a.tar");
        std::fs::write(&p, sample()).unwrap();
        crate::archive::extract::tests_set_attributes(&p, 0x1);
        let got = go(&p, Format::Tar, &[delete("c.txt")]);
        crate::archive::extract::tests_set_attributes(&p, 0x80);
        assert_eq!(got, Err(crate::archive::E_FILE_READ_ONLY));
        only(&t, &p);
    }

    #[test]
    fn cancel_at_any_read_leaves_the_archive_alone() {
        let mut parts = vec![file("c.txt", b"cc")];
        parts.extend((0..40).map(|i| file(&format!("f{i}"), &[i; 3000])));
        let tar = tar_of(&parts);
        let (_s, src) = source("cancel", &[1; 5000]);
        let changes = [
            delete("c.txt"),
            add("n", &src),
            Change::Copy {
                from: "f1".into(),
                to: "copy".into(),
            },
        ];
        for f in FORMATS {
            let bytes = packed(&tar, f);
            // How many checks a whole run makes, then a cancel at some of each part of it.
            let checks = |cancel_at: u64| {
                let t = TempDir::new(&format!("tw-cancel-{f:?}"));
                let p = t.file(name_of(f));
                std::fs::write(&p, &bytes).unwrap();
                CHECKS.with(|c| c.set((0, cancel_at)));
                let got = go(&p, f, &changes);
                let n = CHECKS.with(|c| c.replace((0, u64::MAX))).0;
                if got.is_err() {
                    assert_eq!(got, Err(E_ABORTED));
                    assert!(std::fs::read(&p).unwrap() == bytes);
                }
                only(&t, &p);
                (n, got.is_ok())
            };
            let (all, ok) = checks(u64::MAX);
            assert!(ok && all > 60, "{all}");
            for at in (1..=8).map(|k| all * k / 9) {
                assert!(!checks(at).1, "{f:?}: cancelled at {at} of {all}");
            }
        }
    }

    /// A sparse file as GNU tar and Windows' tar store it in the PAX format 1.0: the map in
    /// front of the data, the real name and size in records.
    fn pax_sparse(real: &str, stored: &str) -> Vec<u8> {
        let mut data = b"1\n4096\n4\n".to_vec();
        data.resize(512, 0);
        data.extend(b"DATA");
        [
            pax(&[
                ("GNU.sparse.major", "1"),
                ("GNU.sparse.minor", "0"),
                ("GNU.sparse.name", real),
                ("GNU.sparse.realsize", "4100"),
            ]),
            file(stored, &data),
        ]
        .concat()
    }

    #[test]
    fn a_pax_sparse_file_has_its_real_name() {
        let tar = tar_of(&[
            pax_sparse("d/big", "d/GNUSparseFile.0/big"),
            file("d/x", b"x"),
        ]);
        let t = TempDir::new("tw-sparse");
        let p = t.file("a.tar");
        std::fs::write(&p, &tar).unwrap();
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let ix = index(&p);
        assert!(ix.get(&w("d\\GNUSparseFile.0")).is_none());
        assert_eq!(ix.get(&w("d\\big")).unwrap().entry.size, 4100);
        for (change, name) in [
            (rename("d\\big", "d\\new"), "d\\new"),
            (rename_tree("d", "k"), "k\\new"),
        ] {
            go(&p, Format::Tar, &[change]).unwrap();
            assert_eq!(index(&p).get(&w(name)).unwrap().entry.size, 4100);
        }
        // Windows' own tar puts the hole back.
        let o = std::process::Command::new(r"C:\Windows\System32\tar.exe")
            .args(["-xOf", "a.tar", "k/new"])
            .current_dir(&t.0)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(o.stdout, [&[0; 4096][..], b"DATA"].concat());
        go(&p, Format::Tar, &[delete("k\\new")]).unwrap();
        assert_eq!(items(&std::fs::read(&p).unwrap()).len(), 1);
    }

    #[test]
    fn a_replaced_file_keeps_its_mode_and_owner() {
        let (_t, src) = source("mode.sh", b"new");
        let add = |inner: &str, attrs| Change::AddFile {
            inner: inner.into(),
            source: src.clone(),
            mtime: 133_000_000_000_000_000,
            attrs,
        };
        let big = [
            pax(&[("uid", "3000000"), ("gid", "3000001"), ("uname", "longer")]),
            file("big", b"old"),
        ]
        .concat();
        let mut link = header(T::Link, "ustar", 0);
        link.set_link_name("run.sh").unwrap();
        let tar = tar_of(&[
            file("run.sh", b"old"),
            raw(link, "link.sh", b""),
            big,
            file("ro.sh", b"old"),
        ]);
        let changes = [
            add("RUN.SH", 0x20),
            add("big", 0x20),
            add("ro.sh", 1),
            add("other", 0x20),
        ];
        for tar in each_format("mode", &tar, &changes) {
            let mut a = tar::Archive::new(&tar[..]);
            let got: Vec<_> = a
                .entries()
                .unwrap()
                .map(|e| {
                    let e = e.unwrap();
                    let h = e.header();
                    let user = h.username().unwrap().unwrap_or("").to_string();
                    let name = e.path().unwrap().to_string_lossy().into_owned();
                    let (mode, uid, gid) = (h.mode(), h.uid(), h.gid());
                    (name, mode.unwrap(), uid.unwrap(), gid.unwrap(), user)
                })
                .collect();
            let want = [
                ("link.sh", 0o755, 1000, 1001, "stas"),
                ("RUN.SH", 0o755, 1000, 1001, "stas"),
                ("big", 0o755, 3_000_000, 3_000_001, "longer"),
                ("ro.sh", 0o555, 1000, 1001, "stas"),
                ("other", 0o644, 0, 0, ""),
            ];
            assert_eq!(
                got,
                want.map(|(n, m, u, g, s)| (n.to_string(), m, u, g, s.to_string()))
            );
        }
    }
}
