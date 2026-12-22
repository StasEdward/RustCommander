//! The listing of an archive as folders: every entry normalized and sanitized, missing
//! parent folders synthesized, name collisions resolved, links classified. Built once per
//! archive (see `cache`), then every folder listing is a hash lookup.

use super::change::{Change, Keys};
use super::sevenz_reader::SevenBlocks;
use super::{E_NOT_ARCHIVE, Format, detect_by_content, names};
use crate::entry::Entry;
use crate::path::WPath;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;

/// Where an entry's data is, for the reader that extracts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Locator {
    /// Index in the zip central directory.
    Zip(usize),
    /// Index in the 7z archive's file list.
    SevenZ(usize),
    /// Position in a tar stream: the entry's ordinal and (for an uncompressed tar) the
    /// byte offset of its data. A GNU sparse file (`sparse`) is not one byte range: its
    /// data must be read through the tar reader, which puts the holes back.
    Tar {
        ordinal: u64,
        data_offset: u64,
        sparse: bool,
    },
    /// Index in a RAR archive's member list (volume sets: the folded list, a split
    /// member counted once).
    Rar(usize),
    /// A hard link whose target is not in the archive: extracting it fails.
    Missing,
    /// A sparse file of a tar in a PAX format: its data is packed in a way the tar reader does
    /// not know. Extracting it fails.
    Unsupported,
    /// A RAR member that starts or continues in a volume that is not there.
    NeedsVolume,
    /// A folder (nothing to read).
    Folder,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkKind {
    /// A symbolic link with its target text: listed, never extracted.
    Symlink(String),
    /// A hard link (tar) to another entry, whose contents it shares.
    Hard(String),
}

#[derive(Debug, Clone)]
pub struct IndexEntry {
    /// Sanitized name, unpacked size, mtime (FILETIME, UTC) and attributes.
    pub entry: Entry,
    pub locator: Locator,
    /// Boxed: nearly no entry is a link, and an index holds one of these for every file
    /// of the archive.
    pub link: Option<Box<LinkKind>>,
    /// The entry's data is encrypted: extracting it needs the archive's password.
    pub encrypted: bool,
}

/// One entry as a format reader reports it, before normalization.
#[derive(Debug, Clone)]
pub(crate) struct RawEntry {
    pub name: String,
    pub kind: RawKind,
    pub size: u64,
    /// FILETIME (UTC), 0 when unknown.
    pub mtime: u64,
    /// Windows attributes (read-only, hidden, system, archive); the directory bit is set
    /// by the index from `kind`.
    pub attrs: u32,
    pub locator: Locator,
    pub encrypted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RawKind {
    File,
    Dir,
    Symlink(String),
    HardLink(String),
    /// Devices, FIFOs and other entries that are not shown.
    Special,
}

/// The entries of one folder of an archive.
struct Folder {
    /// In archive order.
    entries: Vec<IndexEntry>,
    /// Positions in `entries` in the order of their names ignoring case, for `get`. Made
    /// when a name is first looked up in this folder: four bytes an entry, where a second
    /// copy of every name (which a table by name needs) nearly doubled the index.
    by_name: OnceLock<Box<[u32]>>,
}

impl Folder {
    fn new(mut entries: Vec<IndexEntry>) -> Folder {
        entries.shrink_to_fit();
        Folder {
            entries,
            by_name: OnceLock::new(),
        }
    }

    /// The entry called `name`, ignoring case (names in a folder differ by more than case).
    fn get(&self, name: &[u16]) -> Option<&IndexEntry> {
        let by_name = self.by_name.get_or_init(|| {
            let mut order: Vec<u32> = (0..self.entries.len() as u32).collect();
            order.sort_unstable_by(|&a, &b| {
                cmp_upper(
                    &self.entries[a as usize].entry.name,
                    &self.entries[b as usize].entry.name,
                )
            });
            order.into_boxed_slice()
        });
        let at = by_name
            .binary_search_by(|&i| cmp_upper(&self.entries[i as usize].entry.name, name))
            .ok()?;
        self.entries.get(by_name[at] as usize)
    }
}

pub struct ArchiveIndex {
    pub format: Format,
    /// Folder (upper-cased inner path, "" = root) → its entries.
    folders: HashMap<Vec<u16>, Folder>,
    /// Path and stamp of every file the index was read from (one per RAR volume, else
    /// one; empty for indexes not built from a file): its locators are only valid for
    /// those files.
    pub stamp: Vec<(WPath, super::FileStamp)>,
    /// The archive's names are encrypted: listing it needs the password.
    pub headers_encrypted: bool,
    /// The compressed blocks (7z only).
    pub blocks: Option<SevenBlocks>,
    /// A solid archive: a file can only be read after those before it.
    pub solid: bool,
    /// The largest RAR5/7 dictionary a member uses (0 for other formats).
    pub max_dictionary: u64,
    /// The volumes of a RAR set (empty for other formats and plain RARs: one file).
    pub volumes: Vec<WPath>,
    /// The first volume of a RAR set that should follow but is not there.
    pub missing_volume: Option<WPath>,
}

const SEP: u16 = b'\\' as u16;
/// IO_REPARSE_TAG_SYMLINK: symbolic links inside archives show as links in the panel.
const TAG_SYMLINK: u32 = 0xA000_000C;

fn upper(s: &[u16]) -> Vec<u16> {
    String::from_utf16_lossy(s)
        .to_uppercase()
        .encode_utf16()
        .collect()
}

/// The characters of `upper(s)`, without building it.
fn upper_chars(s: &[u16]) -> impl Iterator<Item = char> + '_ {
    char::decode_utf16(s.iter().copied())
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .flat_map(char::to_uppercase)
}

/// An order of names in which two are equal exactly when `upper` makes them the same.
fn cmp_upper(a: &[u16], b: &[u16]) -> std::cmp::Ordering {
    upper_chars(a).cmp(upper_chars(b))
}

fn join(parent: &[u16], name: &[u16]) -> Vec<u16> {
    let mut p = parent.to_vec();
    if !p.is_empty() {
        p.push(SEP);
    }
    p.extend_from_slice(name);
    p
}

impl ArchiveIndex {
    /// Something in the archive is encrypted: its names or a file.
    pub fn encrypted(&self) -> bool {
        self.headers_encrypted
            || self.blocks.as_ref().map_or_else(
                || {
                    self.folders
                        .values()
                        .any(|f| f.entries.iter().any(|e| e.encrypted))
                },
                |b| b.blocks.iter().any(|b| b.encrypted),
            )
    }

    /// Making `changes` needs the archive's password: a 7z whose names are encrypted, or
    /// one with encrypted files that gets new ones or has to unpack some. Zip and tar
    /// never need it.
    pub fn write_needs_password(&self, changes: &[Change]) -> bool {
        let Some(b) = &self.blocks else {
            return false;
        };
        if self.headers_encrypted {
            return true;
        }
        if !self.encrypted() {
            return false;
        }
        if changes.iter().any(|c| matches!(c, Change::AddFile { .. })) {
            return true;
        }
        let keys = Keys::new(changes);
        let mut dropped = vec![0u32; b.blocks.len()];
        for (folder, f) in &self.folders {
            for e in &f.entries {
                let Locator::SevenZ(i) = e.locator else {
                    continue;
                };
                let Some(block) = b.block_of.get(i).copied().flatten() else {
                    continue;
                };
                let block = block as usize;
                let n = String::from_utf16_lossy(&join(folder, &e.entry.name)).to_uppercase();
                if keys.dropped(&n, false) {
                    dropped[block] += 1;
                } else if b.blocks[block].encrypted && keys.copied(&n) {
                    return true;
                }
            }
        }
        b.blocks
            .iter()
            .zip(dropped)
            .any(|(b, gone)| b.encrypted && gone < b.files && (gone > 0 || !b.raw))
    }

    /// Entries of the folder `inner` (components joined by `\`, "" = root).
    pub fn list(&self, inner: &[u16]) -> Option<&[IndexEntry]> {
        self.folders
            .get(&upper(inner))
            .map(|f| f.entries.as_slice())
    }

    /// `inner` itself and, for a folder, everything below it, with inner paths. Folders
    /// come before their contents.
    pub fn subtree(&self, inner: &[u16]) -> Vec<(Vec<u16>, &IndexEntry)> {
        let mut out = Vec::new();
        let Some(top) = self.get(inner) else {
            return out;
        };
        out.push((inner.to_vec(), top));
        if top.entry.is_dir() {
            self.collect(inner, &mut out);
        }
        out
    }

    fn collect<'a>(&'a self, dir: &[u16], out: &mut Vec<(Vec<u16>, &'a IndexEntry)>) {
        for e in self.list(dir).unwrap_or_default() {
            let path = join(dir, &e.entry.name);
            out.push((path.clone(), e));
            if e.entry.is_dir() {
                self.collect(&path, out);
            }
        }
    }

    /// Sum of the unpacked sizes of all files in the subtrees of `items`.
    pub fn total_declared(&self, items: &[Vec<u16>]) -> u64 {
        items
            .iter()
            .flat_map(|i| self.subtree(i))
            .filter(|(_, e)| !e.entry.is_dir())
            .map(|(_, e)| e.entry.size)
            .sum()
    }

    /// How many entries the index holds, folders included: what it costs to keep.
    pub fn entry_count(&self) -> usize {
        self.folders.values().map(|f| f.entries.len()).sum()
    }

    /// How many distinct data locations `wanted` picks (a one-pass read can stop after them).
    pub fn wanted_count(&self, wanted: &dyn Fn(&Locator) -> Option<usize>) -> usize {
        self.folders
            .values()
            .flat_map(|f| &f.entries)
            .map(|e| e.locator)
            .filter(|l| wanted(l).is_some())
            .collect::<std::collections::HashSet<_>>()
            .len()
    }

    /// The entry at `inner` (a file or folder), if any.
    pub fn get(&self, inner: &[u16]) -> Option<&IndexEntry> {
        let split = inner.iter().rposition(|&c| c == SEP);
        let (parent, name) = match split {
            Some(i) => (&inner[..i], &inner[i + 1..]),
            None => (&inner[..0], inner),
        };
        self.folders.get(&upper(parent))?.get(name)
    }
}

/// Reads the archive's catalogue and builds its index. Errors are archive HRESULTs
/// (`E_NOT_ARCHIVE`, `E_DAMAGED`, `E_ENCRYPTED`, the password and volume codes) or Win32
/// HRESULTs for I/O failures. `password` matters for RAR and 7z, whose names can be
/// encrypted. A panic in a reader (a bug a hostile archive can reach) is reported as damage.
pub fn build_index(
    path: &WPath,
    password: Option<&super::Password>,
    cancel: &AtomicBool,
) -> Result<ArchiveIndex, i32> {
    super::guarded(|| build_unguarded(path, password, cancel))
}

/// The format of the archive at `path` by its contents.
pub(crate) fn format_of(path: &WPath) -> Option<Format> {
    detect_by_content(path)
        .or_else(|| super::detect_empty_tar(path))
        .or_else(|| super::detect_sfx(path))
}

fn build_unguarded(
    path: &WPath,
    password: Option<&super::Password>,
    cancel: &AtomicBool,
) -> Result<ArchiveIndex, i32> {
    // Open first so a missing or locked file reports its own error, not "not an archive".
    let stamp = super::file_stamp(path)?;
    let format = format_of(path).ok_or(E_NOT_ARCHIVE)?;
    if format == Format::Rar {
        // The parsed set is dropped here: extraction opens its own (no handle stays open).
        let (raw, info, _set) = super::rar_reader::read_rar(path, password, cancel)?;
        let mut index = from_raw(format, raw);
        index.stamp = info
            .volumes
            .iter()
            .map(|v| super::file_stamp(v).map(|s| (v.clone(), s)))
            .collect::<Result<_, _>>()?;
        index.headers_encrypted = info.headers_encrypted;
        index.solid = info.solid;
        index.max_dictionary = info.max_dictionary;
        index.volumes = if info.volumes.len() > 1 {
            info.volumes
        } else {
            Vec::new()
        };
        index.missing_volume = info.missing_volume;
        return Ok(index);
    }
    if format == Format::SevenZ {
        let ((raw, blocks), names_encrypted) =
            super::sevenz_reader::read_7z(path, password, cancel)?;
        let mut index = from_raw(format, raw);
        index.stamp = vec![(path.clone(), stamp)];
        index.headers_encrypted = names_encrypted;
        index.blocks = Some(blocks);
        return Ok(index);
    }
    let raw = match format {
        Format::Zip => super::zip_reader::read_zip(path, format, cancel)?,
        _ => super::tar_reader::read_tar(path, format, cancel)?,
    };
    let mut index = from_raw(format, raw);
    index.stamp = vec![(path.clone(), stamp)];
    Ok(index)
}

/// A folder while the index is being built: children in archive order, looked up by
/// their upper-cased name. A node can be a folder and hold files of the same name.
#[derive(Default)]
struct Dir {
    children: Vec<Node>,
    by_key: HashMap<String, usize>,
    /// Date and attributes of an explicit folder entry (synthesized folders have none).
    meta: Option<(u64, u32)>,
    /// Locators of the explicit entries for this folder (`x/`, `X/`...).
    entries: Vec<Locator>,
    /// Hidden `.DS_Store` files and special entries in this folder, kept only by
    /// `shown_paths`.
    noise: Vec<(String, Locator)>,
}

struct Node {
    name: String,
    dir: Option<Dir>,
    /// Files whose sanitized name matches this node (case-insensitively), each with its
    /// own spelling.
    files: Vec<(String, RawEntry)>,
}

impl Dir {
    fn node(&mut self, name: &str) -> &mut Node {
        let key = name.to_uppercase();
        let i = match self.by_key.get(&key) {
            Some(&i) => i,
            None => {
                self.children.push(Node {
                    name: name.to_string(),
                    dir: None,
                    files: Vec::new(),
                });
                self.by_key.insert(key, self.children.len() - 1);
                self.children.len() - 1
            }
        };
        &mut self.children[i]
    }

    fn dir(&mut self, name: &str) -> &mut Dir {
        self.node(name).dir.get_or_insert_with(Dir::default)
    }
}

fn hidden_noise(comps: &[String]) -> bool {
    comps
        .first()
        .is_some_and(|c| c.eq_ignore_ascii_case("__MACOSX"))
        || comps
            .last()
            .is_some_and(|c| c.eq_ignore_ascii_case(".DS_Store"))
}

pub(crate) fn from_raw(format: Format, raw: Vec<RawEntry>) -> ArchiveIndex {
    let root = tree(raw, false);
    let mut listed = HashMap::new();
    emit(&root, &[], &mut listed, None);
    let folders = listed
        .into_iter()
        .map(|(path, entries)| (path, Folder::new(entries)))
        .collect();
    ArchiveIndex {
        format,
        folders,
        stamp: Vec::new(),
        headers_encrypted: false,
        blocks: None,
        solid: false,
        max_dictionary: 0,
        volumes: Vec::new(),
        missing_volume: None,
    }
}

/// What a stored entry is, for `shown_paths`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stored {
    File,
    Dir,
    /// A device, FIFO or other entry the listing leaves out.
    Special,
}

/// The inner path the listing shows for each entry of an archive (stored name and
/// kind, in stored order), upper-cased and `\`-joined; None for an entry
/// the listing leaves out. The listing renames clashing names (`x (2)`, `A (2).TXT`), so
/// this, not the stored name, is what a path from the panel means. A hidden `.DS_Store`
/// or special entry gets the path it would have in its folder, so it goes along with it.
pub(crate) fn shown_paths(entries: &[(String, Stored)]) -> Vec<Option<String>> {
    let raw = entries
        .iter()
        .enumerate()
        .map(|(i, (name, kind))| RawEntry {
            name: name.clone(),
            kind: match kind {
                Stored::File => RawKind::File,
                Stored::Dir => RawKind::Dir,
                Stored::Special => RawKind::Special,
            },
            size: 0,
            mtime: 0,
            attrs: 0,
            locator: Locator::Zip(i),
            encrypted: false,
        })
        .collect();
    let root = tree(raw, true);
    let mut shown = HashMap::new();
    emit(&root, &[], &mut HashMap::new(), Some(&mut shown));
    (0..entries.len())
        .map(|i| {
            shown
                .remove(&Locator::Zip(i))
                .map(|p: Vec<u16>| String::from_utf16_lossy(&p).to_uppercase())
        })
        .collect()
}

/// The folder tree of `raw`: entries normalized, hard links resolved. With `keep_noise`,
/// hidden `.DS_Store` files and special entries are attached to their folder (if it is listed anyway).
fn tree(raw: Vec<RawEntry>, keep_noise: bool) -> Dir {
    // Files by normalized path, for resolving hard links: only an archive that has one
    // needs them (tar, RAR), and they are a copy of every path.
    let links = raw.iter().any(|r| matches!(r.kind, RawKind::HardLink(_)));
    let mut files: HashMap<String, (Locator, u64, u64)> = HashMap::new();
    let mut entries = Vec::with_capacity(raw.len());
    let mut noise = Vec::new();
    for r in raw {
        if r.kind == RawKind::Special && !keep_noise {
            continue;
        }
        let Some(comps) = names::normalize(&r.name) else {
            continue;
        };
        if r.kind == RawKind::Special || hidden_noise(&comps) {
            if keep_noise && !comps[0].eq_ignore_ascii_case("__MACOSX") && r.kind != RawKind::Dir {
                noise.push((comps, r.locator));
            }
            continue;
        }
        if links && r.kind == RawKind::File {
            files.insert(
                comps.join("\\").to_uppercase(),
                (r.locator, r.size, r.mtime),
            );
        }
        entries.push((comps, r));
    }
    let mut root = Dir::default();
    for (comps, mut r) in entries {
        if let RawKind::HardLink(target) = &r.kind {
            let key = names::normalize(target).map(|c| c.join("\\").to_uppercase());
            match key.and_then(|k| files.get(&k)) {
                Some(&(loc, size, mtime)) => {
                    r.locator = loc;
                    r.size = size;
                    r.mtime = mtime;
                }
                None => {
                    r.locator = Locator::Missing;
                    r.size = 0;
                }
            }
        }
        let (last, parents) = comps.split_last().expect("normalize never returns empty");
        let mut dir = &mut root;
        for c in parents {
            dir = dir.dir(c);
        }
        if r.kind == RawKind::Dir {
            let d = dir.dir(last);
            d.meta = Some((r.mtime, r.attrs));
            d.entries.push(r.locator);
        } else {
            let files = &mut dir.node(last).files;
            // Nearly every name is one file: room for one, not the four a first push takes
            // (half a kilobyte for each file of the archive while the index is built).
            if files.is_empty() {
                files.reserve_exact(1);
            }
            files.push((last.clone(), r));
        }
    }
    // Only into folders that exist anyway: a hidden file must not make one appear.
    'noise: for (comps, locator) in noise {
        let mut dir = &mut root;
        for c in &comps[..comps.len() - 1] {
            let Some(&i) = dir.by_key.get(&c.to_uppercase()) else {
                continue 'noise;
            };
            let Some(sub) = dir.children[i].dir.as_mut() else {
                continue 'noise;
            };
            dir = sub;
        }
        dir.noise.push((comps[comps.len() - 1].clone(), locator));
    }
    root
}

/// An index of a zip with these entries (name, is a folder), for tests of other crates.
#[doc(hidden)]
pub fn from_raw_for_tests(entries: &[(&str, bool)]) -> ArchiveIndex {
    let raw = entries
        .iter()
        .enumerate()
        .map(|(i, (name, dir))| RawEntry {
            name: (*name).to_string(),
            kind: if *dir { RawKind::Dir } else { RawKind::File },
            size: 1,
            mtime: 0,
            attrs: 0,
            locator: Locator::Zip(i),
            encrypted: false,
        })
        .collect();
    from_raw(Format::Zip, raw)
}

/// Names given so far in one folder (upper-cased), and for each duplicated name the next
/// counter to try, so many duplicates are named in linear time.
#[derive(Default)]
struct Used {
    names: std::collections::HashSet<Vec<u16>>,
    next: HashMap<(Vec<u16>, bool), u32>,
}

/// Gives a name not used yet in this folder (case-insensitive): `name`, or `name (2)`…
fn unique(name: &str, is_dir: bool, used: &mut Used) -> Vec<u16> {
    let w: Vec<u16> = name.encode_utf16().collect();
    let key = upper(&w);
    let pick = if used.names.contains(&key) {
        let start = used.next.get(&(key.clone(), is_dir)).copied().unwrap_or(2);
        let (pick, n) = crate::copy::names::auto_rename_from(&w, is_dir, start, &|n| {
            used.names.contains(&upper(n))
        });
        used.next.insert((key, is_dir), n + 1);
        pick
    } else {
        w
    };
    used.names.insert(upper(&pick));
    pick
}

/// Writes the listing of `dir` (at inner path `path`) and its subfolders into `out`, and
/// into `shown` (when given) the inner path of every entry by its locator. Returns the
/// newest date in it, used for synthesized folders.
fn emit(
    dir: &Dir,
    path: &[u16],
    out: &mut HashMap<Vec<u16>, Vec<IndexEntry>>,
    mut shown: Option<&mut HashMap<Locator, Vec<u16>>>,
) -> u64 {
    use crate::entry::{ATTR_DIRECTORY, ATTR_REPARSE_POINT};
    let mut used = Used::default();
    let mut list = Vec::new();
    let mut newest = 0;
    if let Some(s) = shown.as_deref_mut() {
        for (name, l) in &dir.noise {
            let name: Vec<u16> = name.encode_utf16().collect();
            s.insert(*l, join(path, &name));
        }
    }
    for node in &dir.children {
        if let Some(sub) = &node.dir {
            let name = unique(&node.name, true, &mut used);
            let sub_path = join(path, &name);
            if let Some(s) = shown.as_deref_mut() {
                for l in &sub.entries {
                    s.insert(*l, sub_path.clone());
                }
            }
            let inner_newest = emit(sub, &sub_path, out, shown.as_deref_mut());
            let (mtime, attrs) = sub.meta.unwrap_or((inner_newest, 0));
            newest = newest.max(mtime);
            list.push(IndexEntry {
                entry: Entry::new(
                    &name,
                    0,
                    mtime,
                    (attrs & !ATTR_REPARSE_POINT) | ATTR_DIRECTORY,
                ),
                locator: Locator::Folder,
                link: None,
                encrypted: false,
            });
        }
        for (fname, r) in &node.files {
            let name = unique(fname, false, &mut used);
            if let Some(s) = shown.as_deref_mut() {
                s.insert(r.locator, join(path, &name));
            }
            newest = newest.max(r.mtime);
            let attrs = r.attrs & !(ATTR_DIRECTORY | ATTR_REPARSE_POINT);
            let (attrs, link) = match &r.kind {
                RawKind::Symlink(t) => (
                    attrs | ATTR_REPARSE_POINT,
                    Some(Box::new(LinkKind::Symlink(t.clone()))),
                ),
                RawKind::HardLink(t) => (attrs, Some(Box::new(LinkKind::Hard(t.clone())))),
                _ => (attrs, None),
            };
            let mut entry = Entry::new(&name, r.size, r.mtime, attrs);
            if matches!(link.as_deref(), Some(LinkKind::Symlink(_))) {
                entry.reparse_tag = TAG_SYMLINK;
            }
            list.push(IndexEntry {
                entry,
                locator: r.locator,
                link,
                encrypted: r.encrypted,
            });
        }
    }
    out.insert(upper(path), list);
    newest
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::archive::{E_DAMAGED, E_ENCRYPTED};
    use std::io::Write;

    pub(crate) fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    pub(crate) struct TempDir(pub std::path::PathBuf);
    impl TempDir {
        pub(crate) fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("sc-arc-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            TempDir(p)
        }
        pub(crate) fn file(&self, name: &str) -> std::path::PathBuf {
            self.0.join(name)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn wpath(p: &std::path::Path) -> WPath {
        WPath::parse(&p.to_string_lossy()).unwrap()
    }

    /// The standard test tree: `a\b\c.txt` ("hello c"), `d.txt` ("dd"), empty folder `e`.
    pub(crate) fn make_zip(p: &std::path::Path) {
        let mut z = zip::ZipWriter::new(std::fs::File::create(p).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("a/b/c.txt", o).unwrap();
        z.write_all(b"hello c").unwrap();
        z.start_file("d.txt", o).unwrap();
        z.write_all(b"dd").unwrap();
        z.add_directory("e/", o).unwrap();
        z.finish().unwrap();
    }

    pub(crate) fn tar_tree() -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        let mut add = |name: &str, data: &[u8]| {
            let mut h = tar::Header::new_ustar();
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            h.set_mtime(1_700_000_000);
            h.set_cksum();
            b.append_data(&mut h, name, data).unwrap();
        };
        add("a/b/c.txt", b"hello c");
        add("d.txt", b"dd");
        let mut h = tar::Header::new_ustar();
        h.set_entry_type(tar::EntryType::Directory);
        h.set_size(0);
        h.set_mode(0o755);
        h.set_cksum();
        b.append_data(&mut h, "e/", &[][..]).unwrap();
        b.into_inner().unwrap()
    }

    pub(crate) fn make_7z(p: &std::path::Path) {
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
        let mut wr = ArchiveWriter::create(p).unwrap();
        wr.push_archive_entry(ArchiveEntry::new_directory("a"), None::<&[u8]>)
            .unwrap();
        wr.push_archive_entry(ArchiveEntry::new_directory("a/b"), None::<&[u8]>)
            .unwrap();
        wr.push_archive_entry(ArchiveEntry::new_file("a/b/c.txt"), Some(&b"hello c"[..]))
            .unwrap();
        wr.push_archive_entry(ArchiveEntry::new_file("d.txt"), Some(&b"dd"[..]))
            .unwrap();
        wr.push_archive_entry(ArchiveEntry::new_directory("e"), None::<&[u8]>)
            .unwrap();
        wr.finish().unwrap();
    }

    fn names_of(ix: &ArchiveIndex, inner: &str) -> Vec<String> {
        let mut v: Vec<String> = ix
            .list(&w(inner))
            .unwrap_or_default()
            .iter()
            .map(|e| String::from_utf16_lossy(&e.entry.name))
            .collect();
        v.sort();
        v
    }

    fn index_of(p: &std::path::Path) -> ArchiveIndex {
        build_index(&wpath(p), None, &AtomicBool::new(false)).unwrap()
    }

    fn raw(name: &str, kind: RawKind) -> RawEntry {
        RawEntry {
            name: name.into(),
            kind,
            size: 1,
            mtime: 0,
            attrs: 0,
            locator: Locator::Zip(0),
            encrypted: false,
        }
    }

    #[test]
    fn names_are_found_ignoring_case_as_the_listing_made_them_differ() {
        // What `upper` makes equal is one name, whatever the script; the rest are apart.
        let names = [
            "readme.TXT",
            "Readme (2).txt",
            "ЖУК.md",
            "жук2.md",
            "straße.txt",
            "STRASSE2.txt",
            "a\u{1F600}.bin",
            "ａ.txt",
            "z",
            "A",
        ];
        let entries: Vec<(&str, bool)> = names.iter().map(|n| (*n, false)).collect();
        let ix = from_raw_for_tests(&entries);
        for name in names {
            for spelling in [name.to_string(), name.to_uppercase(), name.to_lowercase()] {
                // A spelling that `upper` tells apart from the name is another name.
                let same = upper(&w(&spelling)) == upper(&w(name));
                let found = ix.get(&w(&spelling)).map(|e| e.entry.name.to_vec());
                assert_eq!(found, same.then(|| w(name)), "{spelling} for {name}");
            }
        }
        assert!(ix.get(&w("readme")).is_none() && ix.get(&w("")).is_none());
        // In a folder too, and the folder itself by any case.
        let ix = from_raw_for_tests(&[("Dir/Sub/File.TXT", false), ("Dir/other", false)]);
        assert_eq!(names_of(&ix, "DIR"), ["Sub", "other"]);
        assert!(ix.get(&w("dir\\SUB\\file.txt")).is_some());
        assert!(ix.get(&w("dir\\sub")).is_some_and(|e| e.entry.is_dir()));
        assert!(ix.get(&w("dir\\sub\\file")).is_none());
    }

    #[test]
    fn lists_nested_zip_with_synth_folders() {
        let t = TempDir::new("nested");
        let p = t.file("t.zip");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&p).unwrap());
        z.start_file("a/b/c.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        z.write_all(b"hello c").unwrap();
        z.finish().unwrap();
        let ix = index_of(&p);
        assert_eq!(ix.format, Format::Zip);
        assert_eq!(names_of(&ix, ""), ["a"]);
        assert!(ix.list(&w("")).unwrap()[0].entry.is_dir());
        assert_eq!(names_of(&ix, "a"), ["b"]);
        let c = &ix.list(&w("A\\B")).unwrap()[0];
        assert_eq!(String::from_utf16_lossy(&c.entry.name), "c.txt");
        assert_eq!(c.entry.size, 7);
        assert!(c.entry.mtime > 0);
        assert!(!c.entry.is_dir());
    }

    #[test]
    fn hides_macos_noise() {
        let ix = from_raw(
            Format::Zip,
            vec![
                raw("__MACOSX/x", RawKind::File),
                raw("a/.DS_Store", RawKind::File),
                raw("a/ok.txt", RawKind::File),
            ],
        );
        assert_eq!(names_of(&ix, ""), ["a"]);
        assert_eq!(names_of(&ix, "a"), ["ok.txt"]);
    }

    #[test]
    fn a_special_entry_has_a_path_but_makes_no_folder() {
        let of = |entries: &[(&str, Stored)]| {
            let v: Vec<(String, Stored)> =
                entries.iter().map(|(n, k)| (n.to_string(), *k)).collect();
            shown_paths(&v)
        };
        let got = of(&[
            ("d/a.txt", Stored::File),
            ("d/fifo", Stored::Special),
            ("e/dev", Stored::Special),
            ("top", Stored::Special),
        ]);
        let want = [Some("D\\A.TXT"), Some("D\\FIFO"), None, Some("TOP")];
        assert_eq!(got, want.map(|w| w.map(String::from)));
    }

    #[test]
    fn many_identical_names_stay_fast() {
        // Each duplicate used to probe " (2)", " (3)"... from the start: quadratic.
        let n = 20_000;
        let entries = (0..n).map(|_| raw("a.txt", RawKind::File)).collect();
        let t = std::time::Instant::now();
        let ix = from_raw(Format::Zip, entries);
        let took = t.elapsed();
        let names: std::collections::HashSet<String> = names_of(&ix, "").into_iter().collect();
        assert_eq!(names.len(), n, "all distinct");
        assert!(names.contains("a.txt") && names.contains("a (2).txt"));
        assert!(names.contains(&format!("a ({n}).txt")));
        assert!(took < std::time::Duration::from_secs(3), "took {took:?}");
    }

    #[test]
    fn case_collision_and_file_folder_clash() {
        let ix = from_raw(
            Format::Zip,
            vec![
                raw("a.txt", RawKind::File),
                raw("A.TXT", RawKind::File),
                raw("x", RawKind::File),
                raw("x/y", RawKind::File),
            ],
        );
        let names = names_of(&ix, "");
        assert_eq!(names.len(), 4, "{names:?}");
        assert!(names.contains(&"a.txt".to_string()));
        assert!(names.contains(&"A (2).TXT".to_string()), "{names:?}");
        assert!(names.contains(&"x".to_string()));
        assert!(names.contains(&"x (2)".to_string()), "{names:?}");
        let x_dir = ix
            .list(&w(""))
            .unwrap()
            .iter()
            .find(|e| e.entry.is_dir())
            .unwrap();
        assert_eq!(String::from_utf16_lossy(&x_dir.entry.name), "x");
        assert_eq!(names_of(&ix, "x"), ["y"]);
    }

    #[test]
    fn empty_and_folder_only_archives() {
        let t = TempDir::new("empty");
        let p = t.file("e.zip");
        zip::ZipWriter::new(std::fs::File::create(&p).unwrap())
            .finish()
            .unwrap();
        assert!(index_of(&p).list(&w("")).unwrap().is_empty());
        let ix = from_raw(
            Format::Zip,
            vec![raw("only/", RawKind::Dir), raw("only/sub", RawKind::Dir)],
        );
        assert_eq!(names_of(&ix, ""), ["only"]);
        assert_eq!(names_of(&ix, "only"), ["sub"]);
        assert!(ix.list(&w("only\\sub")).unwrap().is_empty());
    }

    #[test]
    fn empty_tar_archives_list_empty() {
        // tar writes only its end-of-archive zero blocks; there is no header to recognize.
        let t = TempDir::new("empty-tar");
        let empty = tar::Builder::new(Vec::new()).into_inner().unwrap();
        let tp = t.file("e.tar");
        std::fs::write(&tp, &empty).unwrap();
        let gp = t.file("e.tar.gz");
        {
            let mut e = flate2::write::GzEncoder::new(
                std::fs::File::create(&gp).unwrap(),
                flate2::Compression::default(),
            );
            e.write_all(&empty).unwrap();
            e.finish().unwrap();
        }
        for p in [&tp, &gp] {
            assert!(index_of(p).list(&w("")).unwrap().is_empty(), "{p:?}");
        }
        // Zero blocks are only an empty tar when the name says tar.
        let zp = t.file("zeros.zip");
        std::fs::write(&zp, &empty).unwrap();
        assert_eq!(
            build_index(&wpath(&zp), None, &AtomicBool::new(false)).err(),
            Some(E_NOT_ARCHIVE)
        );
    }

    /// A zip written by hand with a CP437 name (0x81 = 'ü') and no UTF-8 flag.
    #[test]
    fn cp437_names_decode() {
        let name: &[u8] = b"m\x81ller.txt";
        let data: &[u8] = b"x";
        let crc = {
            let mut c = flate2::Crc::new();
            c.update(data);
            c.sum()
        };
        let mut z = Vec::new();
        let local = |z: &mut Vec<u8>| {
            z.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            z.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0]); // ver, flags=0, stored, time, date
            z.extend_from_slice(&crc.to_le_bytes());
            z.extend_from_slice(&(data.len() as u32).to_le_bytes());
            z.extend_from_slice(&(data.len() as u32).to_le_bytes());
            z.extend_from_slice(&(name.len() as u16).to_le_bytes());
            z.extend_from_slice(&0u16.to_le_bytes());
            z.extend_from_slice(name);
            z.extend_from_slice(data);
        };
        local(&mut z);
        let cd_start = z.len() as u32;
        z.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        z.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0]);
        z.extend_from_slice(&crc.to_le_bytes());
        z.extend_from_slice(&(data.len() as u32).to_le_bytes());
        z.extend_from_slice(&(data.len() as u32).to_le_bytes());
        z.extend_from_slice(&(name.len() as u16).to_le_bytes());
        z.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]); // extra, comment, disk, internal attrs
        z.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        z.extend_from_slice(&0u32.to_le_bytes()); // local header offset
        z.extend_from_slice(name);
        let cd_len = z.len() as u32 - cd_start;
        z.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        z.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0]);
        z.extend_from_slice(&cd_len.to_le_bytes());
        z.extend_from_slice(&cd_start.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        let t = TempDir::new("cp437");
        let p = t.file("old.zip");
        std::fs::write(&p, z).unwrap();
        assert_eq!(names_of(&index_of(&p), ""), ["müller.txt"]);
    }

    #[test]
    fn tar_links_and_specials() {
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_ustar();
        h.set_size(5);
        h.set_cksum();
        b.append_data(&mut h, "real.txt", &b"12345"[..]).unwrap();
        let mut link = |ty: tar::EntryType, name: &str, target: &str| {
            let mut h = tar::Header::new_ustar();
            h.set_entry_type(ty);
            h.set_size(0);
            h.set_link_name(target).unwrap();
            h.set_cksum();
            b.append_data(&mut h, name, &[][..]).unwrap();
        };
        link(tar::EntryType::Link, "hard.txt", "real.txt");
        link(tar::EntryType::Symlink, "sym", "real.txt");
        link(tar::EntryType::Link, "dangling", "nowhere.txt");
        let mut h = tar::Header::new_ustar();
        h.set_entry_type(tar::EntryType::Fifo);
        h.set_size(0);
        h.set_cksum();
        b.append_data(&mut h, "pipe", &[][..]).unwrap();
        let t = TempDir::new("links");
        let p = t.file("l.tar");
        std::fs::write(&p, b.into_inner().unwrap()).unwrap();
        let ix = index_of(&p);
        assert_eq!(
            names_of(&ix, ""),
            ["dangling", "hard.txt", "real.txt", "sym"]
        );
        let hard = ix.get(&w("hard.txt")).unwrap();
        let real = ix.get(&w("real.txt")).unwrap();
        assert_eq!(
            hard.link.as_deref(),
            Some(&LinkKind::Hard("real.txt".into()))
        );
        assert_eq!(hard.entry.size, 5);
        assert_eq!(hard.locator, real.locator);
        let sym = ix.get(&w("sym")).unwrap();
        assert_eq!(
            sym.link.as_deref(),
            Some(&LinkKind::Symlink("real.txt".into()))
        );
        assert_eq!(ix.get(&w("dangling")).unwrap().locator, Locator::Missing);
    }

    #[test]
    fn tar_gz_bz2_xz_and_7z_list() {
        let t = TempDir::new("formats");
        let tarb = tar_tree();
        let write = |name: &str, f: &dyn Fn(std::fs::File)| {
            let p = t.file(name);
            f(std::fs::File::create(&p).unwrap());
            p
        };
        let plain = write("t.tar", &|mut f| f.write_all(&tarb).unwrap());
        let gz = write("t.tgz", &|f| {
            let mut e = flate2::write::GzEncoder::new(f, flate2::Compression::default());
            e.write_all(&tarb).unwrap();
            e.finish().unwrap();
        });
        let bz = write("t.tbz", &|f| {
            let mut e = bzip2::write::BzEncoder::new(f, bzip2::Compression::default());
            e.write_all(&tarb).unwrap();
            e.finish().unwrap();
        });
        let xz = write("t.txz", &|f| {
            let mut e = lzma_rust2::XzWriter::new(f, lzma_rust2::XzOptions::default()).unwrap();
            e.write_all(&tarb).unwrap();
            e.finish().unwrap();
        });
        let sz = t.file("t.7z");
        make_7z(&sz);
        let zp = t.file("t.zip");
        make_zip(&zp);
        for (p, fmt) in [
            (&plain, Format::Tar),
            (&gz, Format::TarGz),
            (&bz, Format::TarBz2),
            (&xz, Format::TarXz),
            (&sz, Format::SevenZ),
            (&zp, Format::Zip),
        ] {
            let ix = index_of(p);
            assert_eq!(ix.format, fmt);
            assert_eq!(names_of(&ix, ""), ["a", "d.txt", "e"], "{fmt:?}");
            assert_eq!(names_of(&ix, "a\\b"), ["c.txt"], "{fmt:?}");
            assert_eq!(ix.get(&w("a\\b\\c.txt")).unwrap().entry.size, 7, "{fmt:?}");
            assert_eq!(ix.total_declared(&[w("a"), w("d.txt")]), 9, "{fmt:?}");
            let sub: Vec<String> = ix
                .subtree(&w("a"))
                .iter()
                .map(|(p, _)| String::from_utf16_lossy(p))
                .collect();
            assert_eq!(sub, ["a", "a\\b", "a\\b\\c.txt"], "{fmt:?}");
        }
    }

    #[test]
    fn a_tar_of_several_streams_lists_whole() {
        use crate::archive::streams::tests::{COMPRESSED, packed};
        let t = TempDir::new("streams");
        let tarb = tar_tree();
        for f in COMPRESSED {
            let mut file = packed(&tarb[..700], f);
            file.extend(packed(&tarb[700..], f));
            let p = t.file("s.bin");
            std::fs::write(&p, file).unwrap();
            let ix = index_of(&p);
            assert_eq!(ix.format, f);
            assert_eq!(names_of(&ix, ""), ["a", "d.txt", "e"], "{f:?}");
        }
    }

    #[test]
    fn encrypted_zip_entry_marked() {
        let ix = from_raw(
            Format::Zip,
            vec![RawEntry {
                encrypted: true,
                ..raw("secret.txt", RawKind::File)
            }],
        );
        assert!(ix.get(&w("secret.txt")).unwrap().encrypted);
        let _ = E_ENCRYPTED;
    }

    #[test]
    fn very_deep_entry_does_not_crash() {
        // ~30,000 levels used to overflow the worker's stack in the recursive build.
        let t = TempDir::new("deep");
        let p = t.file("deep.zip");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&p).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("a/".repeat(30_000) + "f.txt", o).unwrap();
        z.write_all(b"x").unwrap();
        z.start_file("ok.txt", o).unwrap();
        z.write_all(b"y").unwrap();
        z.finish().unwrap();
        let ix = build_index(&wpath(&p), None, &AtomicBool::new(false)).unwrap();
        let root: Vec<String> = ix
            .list(&[])
            .unwrap()
            .iter()
            .map(|e| String::from_utf16_lossy(&e.entry.name))
            .collect();
        assert_eq!(root, ["ok.txt"], "the absurd entry is left out");
    }

    /// A tar with one PAX header of `pax_len` bytes (a valid comment record), then a file.
    fn tar_with_pax(pax_len: usize) -> Vec<u8> {
        let fixed = "comment=".len() + 1;
        let mut total = pax_len;
        let body = loop {
            let k = total - total.to_string().len() - 1 - fixed;
            let rec = format!("{total} comment={}\n", "a".repeat(k));
            if rec.len() == total {
                break rec;
            }
            total = pax_len;
            total += rec.len() - pax_len;
        };
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_ustar();
        h.set_entry_type(tar::EntryType::XHeader);
        h.set_size(body.len() as u64);
        h.set_cksum();
        b.append_data(&mut h, "PaxHeader", body.as_bytes()).unwrap();
        let mut h = tar::Header::new_ustar();
        h.set_size(2);
        h.set_cksum();
        b.append_data(&mut h, "f.txt", &b"ff"[..]).unwrap();
        b.into_inner().unwrap()
    }

    fn tgz(t: &TempDir, name: &str, tar: &[u8]) -> std::path::PathBuf {
        let p = t.file(name);
        let mut e = flate2::write::GzEncoder::new(
            std::fs::File::create(&p).unwrap(),
            flate2::Compression::fast(),
        );
        e.write_all(tar).unwrap();
        e.finish().unwrap();
        p
    }

    #[test]
    fn oversized_metadata_header_is_damage() {
        // The tar crate reads PAX and GNU long-name headers whole into memory: a tiny .tar.gz
        // declaring gigabytes there would exhaust memory and abort the process.
        let t = TempDir::new("pax-big");
        let p = tgz(&t, "big.tar.gz", &tar_with_pax(2 << 20));
        assert_eq!(
            build_index(&wpath(&p), None, &AtomicBool::new(false)).err(),
            Some(E_DAMAGED)
        );
        // Normal metadata headers still work.
        let p = tgz(&t, "small.tar.gz", &tar_with_pax(300));
        let ix = build_index(&wpath(&p), None, &AtomicBool::new(false)).unwrap();
        assert!(ix.get(&w("f.txt")).is_some());
    }

    /// Rewrites the checksum of the header at `at` as `"012345\0A"`-style text: digits, a
    /// NUL, then junk. The tar crate reads up to the NUL and accepts it.
    fn odd_checksum(tar: &mut [u8], at: usize) {
        let h = &mut tar[at..at + 512];
        let sum: u32 = h
            .iter()
            .enumerate()
            .map(|(i, &b)| {
                if (148..156).contains(&i) {
                    32
                } else {
                    u32::from(b)
                }
            })
            .sum();
        let field = format!("{sum:06o}\0A");
        h[148..156].copy_from_slice(field.as_bytes());
    }

    #[test]
    fn oversized_metadata_header_with_an_odd_checksum_is_damage() {
        // The guard used to stop checking at a header whose checksum it could not read,
        // while the tar crate read it fine (and the huge PAX header with it).
        let t = TempDir::new("pax-odd");
        let mut big = tar_with_pax(2 << 20);
        odd_checksum(&mut big, 0);
        let p = tgz(&t, "big.tar.gz", &big);
        assert_eq!(
            build_index(&wpath(&p), None, &AtomicBool::new(false)).err(),
            Some(E_DAMAGED)
        );
        // An archive the tar crate accepts is still listed: odd checksums on both headers.
        let mut small = tar_with_pax(300);
        odd_checksum(&mut small, 0);
        let second = 512 + 300usize.div_ceil(512) * 512;
        odd_checksum(&mut small, second);
        let p = tgz(&t, "small.tar.gz", &small);
        let ix = build_index(&wpath(&p), None, &AtomicBool::new(false)).unwrap();
        assert!(ix.get(&w("f.txt")).is_some());
    }

    #[test]
    fn a_header_that_does_not_verify_is_damage() {
        let t = TempDir::new("tar-badsum");
        let mut tar = tar_with_pax(300);
        tar[0] ^= 1; // the first header's name, so its checksum no longer matches
        let p = tgz(&t, "bad.tar.gz", &tar);
        assert_eq!(
            build_index(&wpath(&p), None, &AtomicBool::new(false)).err(),
            Some(E_DAMAGED)
        );
    }

    #[test]
    fn long_names_and_pax_sizes_keep_the_stream_in_step() {
        // GNU long names ('L') and a PAX size= override (data longer than the ustar field
        // says) must not confuse the header guard.
        let mut b = tar::Builder::new(Vec::new());
        let long = format!("{}/{}.txt", "d".repeat(150), "n".repeat(120));
        let mut h = tar::Header::new_gnu();
        h.set_size(3);
        h.set_cksum();
        b.append_data(&mut h, &long, &b"abc"[..]).unwrap();
        let rec = "13 size=1000\n";
        let mut h = tar::Header::new_ustar();
        h.set_entry_type(tar::EntryType::XHeader);
        h.set_size(rec.len() as u64);
        h.set_cksum();
        b.append_data(&mut h, "PaxHeader", rec.as_bytes()).unwrap();
        let mut h = tar::Header::new_ustar();
        h.set_size(0); // the PAX record says 1000
        h.set_cksum();
        // Without into_inner(), which would add the end-of-archive blocks here.
        let mut raw = b.get_ref().clone();
        // The ustar header by hand, then 1000 bytes of data (2 blocks).
        h.set_path("big.bin").unwrap();
        h.set_cksum();
        raw.extend_from_slice(h.as_bytes());
        raw.extend(std::iter::repeat_n(7u8, 1024));
        let mut h = tar::Header::new_ustar();
        h.set_path("last.txt").unwrap();
        h.set_size(1);
        h.set_cksum();
        raw.extend_from_slice(h.as_bytes());
        raw.push(b'z');
        raw.extend(std::iter::repeat_n(0u8, 511 + 1024));
        let t = TempDir::new("pax-step");
        let p = tgz(&t, "step.tar.gz", &raw);
        let ix = build_index(&wpath(&p), None, &AtomicBool::new(false)).unwrap();
        assert_eq!(ix.get(&w("big.bin")).unwrap().entry.size, 1000);
        assert!(
            ix.get(&w("last.txt")).is_some(),
            "still in step after big.bin"
        );
        assert_eq!(ix.list(&w(&"d".repeat(150))).unwrap().len(), 1);
        // A plain tar is listed by seeking over the data: the guard keeps step there too.
        let p = t.file("step.tar");
        std::fs::write(&p, &raw).unwrap();
        let ix = build_index(&wpath(&p), None, &AtomicBool::new(false)).unwrap();
        assert_eq!(ix.get(&w("big.bin")).unwrap().entry.size, 1000);
        assert!(ix.get(&w("last.txt")).is_some());
        assert_eq!(ix.list(&w(&"d".repeat(150))).unwrap().len(), 1);
    }

    #[test]
    fn oversized_metadata_header_in_a_plain_tar_is_damage() {
        let t = TempDir::new("pax-big-plain");
        let p = t.file("big.tar");
        std::fs::write(&p, tar_with_pax(2 << 20)).unwrap();
        assert_eq!(
            build_index(&wpath(&p), None, &AtomicBool::new(false)).err(),
            Some(E_DAMAGED)
        );
        let p = t.file("small.tar");
        std::fs::write(&p, tar_with_pax(300)).unwrap();
        let ix = build_index(&wpath(&p), None, &AtomicBool::new(false)).unwrap();
        assert!(ix.get(&w("f.txt")).is_some());
    }

    #[test]
    fn rar_volume_set_index_stamps_every_volume() {
        let p = crate::archive::tests::rar_fixture("multivol.part2.rar");
        let ix = build_index(&wpath(&p), None, &AtomicBool::new(false)).unwrap();
        assert_eq!(ix.format, Format::Rar);
        assert_eq!(ix.stamp.len(), 3);
        assert_eq!(ix.volumes.len(), 3);
        assert!(ix.get(&w("random_4k.bin")).is_some());
    }

    #[test]
    fn sfx_detected_only_for_exe() {
        // A RAR behind a self-extractor stub: only Ctrl+PgDn on .exe/.sfx looks for it.
        let t = TempDir::new("sfx");
        let mut bytes = vec![0u8; 4096];
        bytes.extend(std::fs::read(crate::archive::tests::rar_fixture("stored.rar")).unwrap());
        let exe = t.file("x.exe");
        std::fs::write(&exe, &bytes).unwrap();
        let bin = t.file("x.bin");
        std::fs::write(&bin, &bytes).unwrap();
        assert_eq!(crate::archive::detect_sfx(&wpath(&exe)), Some(Format::Rar));
        assert_eq!(crate::archive::detect_sfx(&wpath(&bin)), None);
        let ix = build_index(&wpath(&exe), None, &AtomicBool::new(false)).unwrap();
        assert_eq!(ix.format, Format::Rar);
        assert!(!ix.list(&[]).unwrap().is_empty());
        assert_eq!(
            build_index(&wpath(&bin), None, &AtomicBool::new(false)).err(),
            Some(E_NOT_ARCHIVE)
        );
    }

    #[test]
    fn not_an_archive_errors() {
        let t = TempDir::new("bad");
        let txt = t.file("x.zip");
        std::fs::write(&txt, "not a zip at all").unwrap();
        assert_eq!(
            build_index(&wpath(&txt), None, &AtomicBool::new(false)).err(),
            Some(E_NOT_ARCHIVE)
        );
        let good = t.file("g.zip");
        make_zip(&good);
        let bytes = std::fs::read(&good).unwrap();
        let cut = t.file("cut.zip");
        std::fs::write(&cut, &bytes[..bytes.len() / 2]).unwrap();
        assert_eq!(
            build_index(&wpath(&cut), None, &AtomicBool::new(false)).err(),
            Some(E_DAMAGED)
        );
    }
}
