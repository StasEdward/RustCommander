//! Changing a zip archive: a new archive is written next to the old one (unchanged entries
//! copied raw, new ones compressed), then swapped in (see `swap`). A failure or Cancel at
//! any point leaves the original archive as it was and no temp file behind. How changes
//! find the entries is in `change`.

use super::change::{
    Change, Keys, added_bytes, norm, refuse_taken, stored_folders, stored_name, upper,
};
use super::extract::CHUNK;
use super::index::Stored;
use super::swap::{Rewrite, extended};
use super::{E_DAMAGED, E_DUPLICATE_NAMES, io_hr};
use crate::copy::file::{Control, Counters, E_ABORTED};
use crate::path::WPath;
use std::collections::HashMap;
use std::io::{BufWriter, Read, Write};
use std::sync::atomic::Ordering;

fn zip_err(e: &zip::result::ZipError) -> i32 {
    match e {
        zip::result::ZipError::Io(io) => io_hr(io),
        _ => E_DAMAGED,
    }
}

/// A FILETIME as a zip (DOS, local time) date; now when 0 or out of range.
fn dos_time(ft: u64) -> zip::DateTime {
    local_parts(ft)
        .and_then(|(y, mo, d, h, mi, s)| zip::DateTime::from_date_and_time(y, mo, d, h, mi, s).ok())
        .unwrap_or_else(zip::DateTime::default_for_write)
}

#[cfg(windows)]
fn local_parts(ft: u64) -> Option<(u16, u8, u8, u8, u8, u8)> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    if ft == 0 {
        return None;
    }
    let ftime = FILETIME {
        dwLowDateTime: ft as u32,
        dwHighDateTime: (ft >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: valid pointers to stack values for the duration of the calls.
    unsafe {
        FileTimeToSystemTime(&ftime, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some((
        local.wYear,
        local.wMonth as u8,
        local.wDay as u8,
        local.wHour as u8,
        local.wMinute as u8,
        local.wSecond as u8,
    ))
}

#[cfg(not(windows))]
fn local_parts(_: u64) -> Option<(u16, u8, u8, u8, u8, u8)> {
    None
}

/// The entry count of the zip's end of central directory record (Zip64 one when needed),
/// or None when it cannot be read.
fn cd_entry_count(file: &std::fs::File, size: u64) -> Option<u64> {
    use std::io::{Seek, SeekFrom};
    const EOCD: [u8; 4] = [0x50, 0x4b, 5, 6];
    const LOCATOR: [u8; 4] = [0x50, 0x4b, 6, 7];
    const EOCD64: [u8; 4] = [0x50, 0x4b, 6, 6];
    let mut f = file;
    let tail_len = size.min(22 + 0xFFFF);
    f.seek(SeekFrom::Start(size - tail_len)).ok()?;
    let mut tail = vec![0u8; tail_len as usize];
    f.read_exact(&mut tail).ok()?;
    let pos = (0..=tail.len().checked_sub(22)?)
        .rev()
        .find(|&i| tail[i..i + 4] == EOCD)?;
    let total = u16::from_le_bytes([tail[pos + 10], tail[pos + 11]]);
    if total != 0xFFFF {
        return Some(u64::from(total));
    }
    let loc = pos.checked_sub(20)?;
    if tail[loc..loc + 4] != LOCATOR {
        return None;
    }
    let offset = u64::from_le_bytes(tail[loc + 8..loc + 16].try_into().ok()?);
    f.seek(SeekFrom::Start(offset)).ok()?;
    let mut rec = [0u8; 56];
    f.read_exact(&mut rec).ok()?;
    if rec[0..4] != EOCD64 {
        return None;
    }
    Some(u64::from_le_bytes(rec[32..40].try_into().ok()?))
}

/// `E_DUPLICATE_NAMES` when a change touches an entry whose name another entry also has,
/// differing only in case (`readme.txt` and `README.TXT`): matching by name could not
/// tell them apart, and the one the user did not pick would be changed too.
fn refuse_case_clashes<R: Read + std::io::Seek>(
    src: &mut zip::ZipArchive<R>,
    keys: &Keys,
) -> Result<(), i32> {
    let mut count: HashMap<String, usize> = HashMap::new();
    for i in 0..src.len() {
        let f = src.by_index_raw(i).map_err(|e| zip_err(&e))?;
        if let Some(n) = norm(&f.name().map_err(|e| zip_err(&e))?) {
            *count.entry(n).or_default() += 1;
        }
    }
    if count.iter().any(|(n, k)| *k > 1 && keys.touched(n)) {
        return Err(E_DUPLICATE_NAMES);
    }
    Ok(())
}

/// How the files a rewrite adds are written: the Deflate level (0: stored) and the password
/// that encrypts them with AES-256, if any. The default is what F5 into a zip writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewEntries {
    pub level: i64,
    pub password: Option<super::Password>,
}

impl Default for NewEntries {
    fn default() -> Self {
        NewEntries {
            level: 6,
            password: None,
        }
    }
}

/// Makes an empty zip at `path`, which must not exist yet: the start of a new archive that
/// a rewrite then fills.
pub fn create_empty(path: &WPath) -> Result<(), i32> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(extended(path))
        .map_err(|e| io_hr(&e))?;
    zip::ZipWriter::new(file)
        .finish()
        .map(drop)
        .map_err(|e| zip_err(&e))
}

/// Rewrites `archive` with `changes` (see the module doc). The caller holds the archive's
/// write gate and has settled conflicts. A panic while reading the old archive (a decoder
/// bug its data can reach) fails the rewrite as damage; the temp file goes and the archive
/// stays as it was.
pub fn rewrite(
    archive: &WPath,
    changes: &[Change],
    ctl: &Control,
    counters: &Counters,
) -> Result<(), i32> {
    super::guarded(|| rewrite_unguarded(archive, changes, &NewEntries::default(), ctl, counters))
}

/// `rewrite`, writing the added files as `new` says.
pub fn rewrite_with(
    archive: &WPath,
    changes: &[Change],
    new: &NewEntries,
    ctl: &Control,
    counters: &Counters,
) -> Result<(), i32> {
    super::guarded(|| rewrite_unguarded(archive, changes, new, ctl, counters))
}

fn rewrite_unguarded(
    archive: &WPath,
    changes: &[Change],
    new: &NewEntries,
    ctl: &Control,
    counters: &Counters,
) -> Result<(), i32> {
    if ctl.is_cancelled() {
        return Err(E_ABORTED);
    }
    let (mut rw, file) = Rewrite::begin(archive, added_bytes(changes)?)?;
    let size = file.metadata().map_err(|e| io_hr(&e))?.len();
    let stored_count = cd_entry_count(&file, size);
    let mut src = zip::ZipArchive::new(std::io::BufReader::with_capacity(super::PASS_BUFFER, file))
        .map_err(|e| zip_err(&e))?;
    // The reader keeps one of several entries with the same name: a rewrite would lose
    // the others. The reader says so itself; the count in the end record also catches
    // entries it left out for any other reason, when that record can be read.
    if src.has_duplicate_names() || stored_count.is_some_and(|n| n != src.len() as u64) {
        return Err(E_DUPLICATE_NAMES);
    }
    let keys = Keys::new(changes);
    refuse_case_clashes(&mut src, &keys)?;
    let mut stored = Vec::with_capacity(src.len());
    for i in 0..src.len() {
        let f = src.by_index_raw(i).map_err(|e| zip_err(&e))?;
        let kind = if f.is_dir() {
            Stored::Dir
        } else {
            Stored::File
        };
        stored.push((f.name().map_err(|e| zip_err(&e))?.into_owned(), kind));
    }
    let shown = super::index::shown_paths(&stored);
    let folders = stored_folders(&stored, &shown);
    let (mut moved, mut stay) = (Vec::new(), Vec::new());
    for ((name, kind), n) in stored.iter().zip(&shown) {
        let Some(n) = n.as_deref().filter(|n| !keys.dropped(n, false)) else {
            continue;
        };
        let dir = *kind == Stored::Dir;
        match keys.renamed(n, name, &folders) {
            Some(new) => moved.push((new, dir)),
            None => stay.push((n, name.as_str(), dir)),
        }
        moved.extend(keys.copies(n, name, &folders).into_iter().map(|c| (c, dir)));
    }
    let there = refuse_taken(changes, &folders, moved.into_iter(), stay.into_iter())?;
    let out = rw.create_temp()?;
    let mut w = zip::ZipWriter::new(BufWriter::with_capacity(CHUNK, out));
    if !src.comment().is_empty() {
        w.set_raw_comment(src.comment().into())
            .map_err(|e| zip_err(&e))?;
    }
    for i in 0..src.len() {
        if !ctl.wait_if_paused() || ctl.is_cancelled() {
            return Err(E_ABORTED);
        }
        let packed = src
            .by_index_raw(i)
            .map_err(|e| zip_err(&e))?
            .compressed_size();
        let stored = &stored[i].0;
        let n = shown[i].as_deref();
        if n.is_some_and(|n| keys.dropped(n, false)) {
            continue;
        }
        let renamed = n.and_then(|n| keys.renamed(n, stored, &folders));
        let f = src.by_index_raw(i).map_err(|e| zip_err(&e))?;
        match renamed {
            Some(new) => w.raw_copy_file_rename(f, new),
            None => w.raw_copy_file(f),
        }
        .map_err(|e| zip_err(&e))?;
        counters.bytes_done.fetch_add(packed, Ordering::Relaxed);
        // Copies inside the archive: the same raw data again under the new names.
        let copies = n.map_or_else(Vec::new, |n| keys.copies(n, stored, &folders));
        for to in copies {
            let f = src.by_index_raw(i).map_err(|e| zip_err(&e))?;
            w.raw_copy_file_rename(f, to).map_err(|e| zip_err(&e))?;
            counters.bytes_done.fetch_add(packed, Ordering::Relaxed);
        }
    }
    let mut buf = vec![0u8; CHUNK];
    for c in changes {
        match c {
            Change::AddDir { inner } if there.contains(&upper(inner)) => {}
            Change::AddDir { inner } => {
                let opts = zip::write::SimpleFileOptions::default()
                    .last_modified_time(zip::DateTime::default_for_write());
                w.add_directory(format!("{}/", stored_name(inner, &folders)), opts)
                    .map_err(|e| zip_err(&e))?;
            }
            Change::AddFile {
                inner,
                source,
                mtime,
                attrs,
            } => {
                let mut input = std::fs::File::open(extended(source)).map_err(|e| io_hr(&e))?;
                let len = input.metadata().map_err(|e| io_hr(&e))?.len();
                let method = match new.level {
                    0 => zip::CompressionMethod::Stored,
                    _ => zip::CompressionMethod::Deflated,
                };
                let level = (new.level > 0).then_some(new.level);
                let password = new.password.as_ref().map(|p| {
                    zeroize::Zeroizing::new(String::from_utf8_lossy(p.bytes()).into_owned())
                });
                let opts = zip::write::SimpleFileOptions::default()
                    .compression_method(method)
                    .compression_level(level)
                    .last_modified_time(dos_time(*mtime))
                    .large_file(len >= 0xFFFF_0000)
                    .external_attributes(attrs & 0x27);
                let opts = match &password {
                    Some(p) => opts.with_aes_encryption(zip::AesMode::Aes256, p),
                    None => opts,
                };
                w.start_file(stored_name(inner, &folders), opts)
                    .map_err(|e| zip_err(&e))?;
                counters.file_total.store(len, Ordering::Relaxed);
                counters.file_done.store(0, Ordering::Relaxed);
                loop {
                    if !ctl.wait_if_paused() || ctl.is_cancelled() {
                        return Err(E_ABORTED);
                    }
                    let n = match input.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(io_hr(&e)),
                    };
                    w.write_all(&buf[..n]).map_err(|e| io_hr(&e))?;
                    counters.file_done.fetch_add(n as u64, Ordering::Relaxed);
                    counters.bytes_done.fetch_add(n as u64, Ordering::Relaxed);
                }
            }
            _ => {}
        }
    }
    let out = w.finish().map_err(|e| zip_err(&e))?;
    let out = out.into_inner().map_err(|e| io_hr(e.error()))?;
    drop(src); // our read handle on the original
    rw.commit(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::index::tests::{TempDir, wpath};
    use crate::copy::file::{Control, Counters};
    use std::io::{Read, Write};

    fn zip_of(p: &std::path::Path, entries: &[(&str, &[u8])]) {
        let mut z = zip::ZipWriter::new(std::fs::File::create(p).unwrap());
        for (name, data) in entries {
            if name.ends_with('/') {
                z.add_directory(*name, zip::write::SimpleFileOptions::default())
                    .unwrap();
            } else {
                z.start_file(*name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                z.write_all(data).unwrap();
            }
        }
        z.finish().unwrap();
    }

    /// (name, raw compressed bytes, crc, method) of every entry, in order.
    fn raw_entries(p: &std::path::Path) -> Vec<(String, Vec<u8>, u32, String)> {
        let mut za = zip::ZipArchive::new(std::fs::File::open(p).unwrap()).unwrap();
        (0..za.len())
            .map(|i| {
                let mut f = za.by_index_raw(i).unwrap();
                let mut v = Vec::new();
                f.read_to_end(&mut v).unwrap();
                (
                    f.name().unwrap().into_owned(),
                    v,
                    f.crc32(),
                    format!("{:?}", f.compression()),
                )
            })
            .collect()
    }

    fn read_entry(p: &std::path::Path, name: &str) -> Option<Vec<u8>> {
        let mut za = zip::ZipArchive::new(std::fs::File::open(p).unwrap()).unwrap();
        let mut f = za.by_name(name).ok()?;
        let mut v = Vec::new();
        f.read_to_end(&mut v).unwrap();
        Some(v)
    }

    fn names(p: &std::path::Path) -> Vec<String> {
        raw_entries(p).into_iter().map(|e| e.0).collect()
    }

    fn no_temp_left(dir: &std::path::Path) -> bool {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .all(|e| !e.file_name().to_string_lossy().contains(".rc-tmp-"))
    }

    fn leftovers(dir: &std::path::Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".rc-"))
            .collect();
        v.sort();
        v
    }

    #[test]
    fn rewrite_of_a_zip_with_a_long_path() {
        let t = TempDir::new("zw-long");
        let mut dir = t.0.clone();
        while dir.as_os_str().len() < 280 {
            dir.push("a-rather-long-folder-name-for-the-path");
        }
        std::fs::create_dir_all(&dir).unwrap();
        let z = dir.join("a.zip");
        zip_of(&z, &[("a.txt", b"a"), ("b.txt", b"b")]);
        assert!(z.as_os_str().len() > 260);
        go(
            &z,
            &[Change::Delete {
                inner: "a.txt".into(),
            }],
        )
        .unwrap();
        assert_eq!(names(&z), ["b.txt"]);
        assert!(leftovers(&dir).is_empty(), "{:?}", leftovers(&dir));
    }

    #[test]
    fn rewrite_leaves_no_backup() {
        let t = TempDir::new("zw-no-backup");
        let z = t.file("a.zip");
        zip_of(&z, &[("a.txt", b"a"), ("b.txt", b"b")]);
        go(
            &z,
            &[Change::Delete {
                inner: "a.txt".into(),
            }],
        )
        .unwrap();
        assert_eq!(names(&z), ["b.txt"]);
        assert!(leftovers(&t.0).is_empty(), "{:?}", leftovers(&t.0));
    }

    /// The processor time this thread has used in user mode: other tests running at the same
    /// time, a slow disk or a virus scanner do not count.
    fn cpu_time() -> std::time::Duration {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
        let mut t = [FILETIME::default(); 4];
        let [created, ended, kernel, user] = &mut t;
        // SAFETY: the pseudo handle of this thread is always valid, and the four pointers
        // are to live FILETIMEs.
        unsafe { GetThreadTimes(GetCurrentThread(), created, ended, kernel, user) }.unwrap();
        let ticks = u64::from(user.dwHighDateTime) << 32 | u64::from(user.dwLowDateTime);
        std::time::Duration::from_nanos(ticks * 100)
    }

    #[test]
    fn many_changes_to_a_large_archive_do_not_compare_every_pair() {
        let t = TempDir::new("zw-many");
        let z = t.file("a.zip");
        let n = 20_000;
        let mut w = zip::ZipWriter::new(std::fs::File::create(&z).unwrap());
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for i in 0..n {
            w.start_file(format!("d{}/f{i}.txt", i % 50), stored)
                .unwrap();
            w.write_all(b"x").unwrap();
        }
        w.finish().unwrap();
        // Half the entries deleted, a tenth renamed, and a few folders copied.
        let mut changes: Vec<Change> = (0..n)
            .step_by(2)
            .map(|i| Change::Delete {
                inner: format!("d{}\\f{i}.txt", i % 50),
            })
            .collect();
        changes.extend((1..n).step_by(10).map(|i| Change::Rename {
            from: format!("d{}\\f{i}.txt", i % 50),
            to: format!("d{}\\g{i}.txt", i % 50),
        }));
        changes.extend((0..5).map(|d| Change::CopyTree {
            from: format!("d{d}"),
            to: format!("copy{d}"),
        }));
        let started = cpu_time();
        go(&z, &changes).unwrap();
        let took = cpu_time() - started;
        let names = names(&z);
        // d0, d2 and d4 hold even numbers only, all deleted; d1 and d3 are copied whole.
        assert_eq!(names.len(), n / 2 + 2 * (n / 50));
        assert!(names.contains(&"d1/g1.txt".to_string()));
        assert!(names.contains(&"copy1/f1.txt".to_string()));
        assert!(!names.contains(&"d1/f1.txt".to_string()));
        assert!(took < std::time::Duration::from_secs(3), "took {took:?}");
    }

    #[test]
    fn a_rewrite_removes_leftovers_of_a_run_that_crashed() {
        let t = TempDir::new("zw-stale-rewrite");
        let z = t.file("a.zip");
        zip_of(&z, &[("a.txt", b"a"), ("b.txt", b"b")]);
        // No process ever has this id.
        let dead = u32::MAX - 3;
        std::fs::write(t.file(&format!("a.zip.rc-tmp-{dead}-1")), b"half").unwrap();
        std::fs::write(t.file(&format!("a.zip.rc-bak-{dead}-2")), b"old").unwrap();
        go(
            &z,
            &[Change::Delete {
                inner: "a.txt".into(),
            }],
        )
        .unwrap();
        assert!(leftovers(&t.0).is_empty(), "{:?}", leftovers(&t.0));
    }

    #[test]
    fn a_new_zip_takes_the_chosen_level_and_password() {
        let t = TempDir::new("zw-new");
        let z = t.file("new.zip");
        create_empty(&wpath(&z)).unwrap();
        assert!(build_ok(&z), "an empty zip opens");
        let a = src(&t, "a.txt", &b"aaaa".repeat(100));
        let add = [Change::AddFile {
            inner: "a.txt".into(),
            source: a,
            mtime: 0,
            attrs: 0,
        }];
        let new = NewEntries {
            level: 0,
            password: Some(crate::archive::Password::new("secret")),
        };
        rewrite_with(
            &wpath(&z),
            &add,
            &new,
            &Control::default(),
            &Counters::default(),
        )
        .unwrap();
        let mut za = zip::ZipArchive::new(std::fs::File::open(&z).unwrap()).unwrap();
        let f = za.by_index_data(0).unwrap();
        assert!(f.encrypted());
        assert_eq!(f.compression(), zip::CompressionMethod::Stored);
        drop(f);
        let mut s = String::new();
        za.by_index_decrypt(0, b"secret")
            .unwrap()
            .read_to_string(&mut s)
            .unwrap();
        assert!(s.starts_with("aaaa"));
        assert!(
            create_empty(&wpath(&z)).is_err(),
            "an existing file is never replaced"
        );
    }

    fn build_ok(p: &std::path::Path) -> bool {
        crate::archive::build_index(&wpath(p), None, &std::sync::atomic::AtomicBool::new(false))
            .is_ok()
    }
    fn go(p: &std::path::Path, changes: &[Change]) -> Result<(), i32> {
        rewrite(
            &wpath(p),
            changes,
            &Control::default(),
            &Counters::default(),
        )
    }

    fn src(t: &TempDir, name: &str, data: &[u8]) -> WPath {
        let f = t.file(name);
        std::fs::write(&f, data).unwrap();
        wpath(&f)
    }

    #[test]
    fn unchanged_entries_are_copied_raw() {
        let t = TempDir::new("zw-raw");
        let z = t.file("a.zip");
        zip_of(
            &z,
            &[
                ("one.txt", b"one one one"),
                ("dir/", b""),
                ("dir/two.txt", b"two"),
            ],
        );
        let before = raw_entries(&z);
        let s = src(&t, "new.txt", b"brand new");
        go(
            &z,
            &[Change::AddFile {
                inner: "new.txt".into(),
                source: s,
                mtime: 0,
                attrs: 0,
            }],
        )
        .unwrap();
        let after = raw_entries(&z);
        assert_eq!(
            &after[..before.len()],
            &before[..],
            "same bytes, crc, method, order"
        );
        assert_eq!(read_entry(&z, "new.txt").unwrap(), b"brand new");
        assert!(no_temp_left(&t.0));
    }

    #[test]
    fn replace_delete_rename() {
        let t = TempDir::new("zw-rdr");
        let z = t.file("a.zip");
        zip_of(
            &z,
            &[
                ("a.txt", b"old a"),
                ("b.txt", b"bbb"),
                ("c.txt", b"ccc"),
                ("e.txt", b"eee"),
            ],
        );
        let s = src(&t, "a2.txt", b"new a");
        go(
            &z,
            &[
                Change::AddFile {
                    inner: "a.txt".into(),
                    source: s,
                    mtime: 0,
                    attrs: 0,
                },
                Change::Delete {
                    inner: "B.TXT".into(),
                },
                Change::Rename {
                    from: "c.txt".into(),
                    to: "d.txt".into(),
                },
            ],
        )
        .unwrap();
        assert_eq!(read_entry(&z, "a.txt").unwrap(), b"new a");
        assert!(read_entry(&z, "b.txt").is_none());
        assert!(read_entry(&z, "c.txt").is_none());
        assert_eq!(read_entry(&z, "d.txt").unwrap(), b"ccc");
        assert_eq!(read_entry(&z, "e.txt").unwrap(), b"eee");
    }

    #[test]
    fn folder_rename_and_delete_tree() {
        let t = TempDir::new("zw-tree");
        let z = t.file("a.zip");
        zip_of(
            &z,
            &[
                ("sub/", b""),
                ("sub/x.txt", b"x"),
                ("sub/in/y.txt", b"y"),
                ("keep.txt", b"k"),
            ],
        );
        go(
            &z,
            &[Change::RenameTree {
                from: "sub".into(),
                to: "new".into(),
            }],
        )
        .unwrap();
        let n = names(&z);
        assert!(
            n.contains(&"new/".to_string()) && n.contains(&"new/x.txt".to_string()),
            "{n:?}"
        );
        assert!(n.contains(&"new/in/y.txt".to_string()));
        assert!(!n.iter().any(|e| e.starts_with("sub")));
        go(
            &z,
            &[Change::DeleteTree {
                inner: "new".into(),
                keep_special: false,
            }],
        )
        .unwrap();
        assert_eq!(names(&z), ["keep.txt"]);
    }

    #[test]
    fn copy_within() {
        let t = TempDir::new("zw-copy");
        let z = t.file("a.zip");
        zip_of(&z, &[("x.txt", b"xx"), ("d/", b""), ("d/q.txt", b"q")]);
        go(
            &z,
            &[
                Change::Copy {
                    from: "x.txt".into(),
                    to: "d\\x.txt".into(),
                },
                Change::CopyTree {
                    from: "d".into(),
                    to: "e".into(),
                },
            ],
        )
        .unwrap();
        assert_eq!(read_entry(&z, "x.txt").unwrap(), b"xx");
        assert_eq!(read_entry(&z, "d/x.txt").unwrap(), b"xx");
        assert_eq!(read_entry(&z, "e/q.txt").unwrap(), b"q");
        assert_eq!(read_entry(&z, "d/q.txt").unwrap(), b"q");
    }

    #[test]
    fn add_folder_and_file_inside() {
        let t = TempDir::new("zw-adddir");
        let z = t.file("a.zip");
        zip_of(&z, &[("x.txt", b"xx")]);
        let s = src(&t, "f.txt", b"f");
        go(
            &z,
            &[
                Change::AddDir {
                    inner: "New folder".into(),
                },
                Change::AddFile {
                    inner: "New folder\\f.txt".into(),
                    source: s,
                    mtime: 0,
                    attrs: 0,
                },
            ],
        )
        .unwrap();
        let n = names(&z);
        assert!(n.contains(&"New folder/".to_string()), "{n:?}");
        assert_eq!(read_entry(&z, "New folder/f.txt").unwrap(), b"f");
    }

    #[test]
    fn last_entry_removed_leaves_empty_zip() {
        let t = TempDir::new("zw-empty");
        let z = t.file("a.zip");
        zip_of(&z, &[("only.txt", b"o")]);
        go(
            &z,
            &[Change::Delete {
                inner: "only.txt".into(),
            }],
        )
        .unwrap();
        assert!(z.exists());
        assert!(names(&z).is_empty());
    }

    #[test]
    fn cancel_leaves_original_identical() {
        let t = TempDir::new("zw-cancel");
        let z = t.file("a.zip");
        zip_of(&z, &[("x.txt", b"xx")]);
        let before = std::fs::read(&z).unwrap();
        let s = src(&t, "big.bin", &vec![7u8; 4 << 20]);
        let ctl = Control::default();
        ctl.cancel();
        let r = rewrite(
            &wpath(&z),
            &[Change::AddFile {
                inner: "big.bin".into(),
                source: s,
                mtime: 0,
                attrs: 0,
            }],
            &ctl,
            &Counters::default(),
        );
        assert_eq!(r, Err(crate::copy::file::E_ABORTED));
        assert_eq!(std::fs::read(&z).unwrap(), before);
        assert!(no_temp_left(&t.0));
    }

    #[test]
    fn failure_leaves_original_identical() {
        let t = TempDir::new("zw-fail");
        let z = t.file("a.zip");
        zip_of(&z, &[("x.txt", b"xx")]);
        let before = std::fs::read(&z).unwrap();
        let gone = wpath(&t.file("not-there.txt"));
        let r = go(
            &z,
            &[Change::AddFile {
                inner: "n.txt".into(),
                source: gone,
                mtime: 0,
                attrs: 0,
            }],
        );
        assert!(r.is_err());
        assert_eq!(std::fs::read(&z).unwrap(), before);
        assert!(no_temp_left(&t.0));
    }

    #[test]
    fn locked_archive_fails_cleanly() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = TempDir::new("zw-locked");
        let z = t.file("a.zip");
        zip_of(&z, &[("x.txt", b"xx")]);
        let before = std::fs::read(&z).unwrap();
        // Another program has it open for writing (read sharing only).
        let hold = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0x1)
            .open(&z)
            .unwrap();
        let r = go(
            &z,
            &[Change::Delete {
                inner: "x.txt".into(),
            }],
        );
        assert!(r.is_err(), "{r:?}");
        drop(hold);
        assert_eq!(std::fs::read(&z).unwrap(), before);
        assert!(no_temp_left(&t.0));
    }

    #[test]
    fn keeps_motw_attributes_and_comment() {
        use std::os::windows::fs::MetadataExt;
        let t = TempDir::new("zw-motw");
        let z = t.file("a.zip");
        {
            let mut w = zip::ZipWriter::new(std::fs::File::create(&z).unwrap());
            w.set_comment("hello comment").unwrap();
            w.start_file("x.txt", zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(b"xx").unwrap();
            w.finish().unwrap();
        }
        let zone = "[ZoneTransfer]\r\nZoneId=3\r\n";
        std::fs::write(format!("{}:Zone.Identifier", z.display()), zone).unwrap();
        let hidden = 0x2;
        crate::archive::extract::tests_set_attributes(&z, hidden);
        go(
            &z,
            &[Change::Delete {
                inner: "x.txt".into(),
            }],
        )
        .unwrap();
        let got = std::fs::read_to_string(format!("{}:Zone.Identifier", z.display())).unwrap();
        assert_eq!(got, zone);
        assert_ne!(std::fs::metadata(&z).unwrap().file_attributes() & hidden, 0);
        let za = zip::ZipArchive::new(std::fs::File::open(&z).unwrap()).unwrap();
        assert_eq!(za.comment(), b"hello comment");
    }

    #[test]
    fn epub_mimetype_stays_first() {
        let t = TempDir::new("zw-epub");
        let z = t.file("book.epub");
        {
            let mut w = zip::ZipWriter::new(std::fs::File::create(&z).unwrap());
            let stored = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            w.start_file("mimetype", stored).unwrap();
            w.write_all(b"application/epub+zip").unwrap();
            w.start_file("OEBPS/c.xhtml", zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(b"<html/>").unwrap();
            w.finish().unwrap();
        }
        let s = src(&t, "n.css", b"body{}");
        go(
            &z,
            &[Change::AddFile {
                inner: "OEBPS\\n.css".into(),
                source: s,
                mtime: 0,
                attrs: 0,
            }],
        )
        .unwrap();
        let e = raw_entries(&z);
        assert_eq!(e[0].0, "mimetype");
        assert_eq!(e[0].3, "Stored");
    }

    #[test]
    fn added_file_keeps_time_and_attributes() {
        let t = TempDir::new("zw-meta");
        let z = t.file("a.zip");
        zip_of(&z, &[("x.txt", b"xx")]);
        let s = src(&t, "m.txt", b"m");
        // 2023-11-14 22:13:20 UTC
        let ft = crate::archive::unix_to_filetime(1_700_000_000);
        go(
            &z,
            &[Change::AddFile {
                inner: "m.txt".into(),
                source: s,
                mtime: ft,
                attrs: 0x1,
            }],
        )
        .unwrap();
        let mut za = zip::ZipArchive::new(std::fs::File::open(&z).unwrap()).unwrap();
        let f = za.by_name("m.txt").unwrap();
        assert_eq!(f.external_attributes() & 0x1, 0x1, "read-only kept");
        let dt = f.last_modified().unwrap();
        assert_eq!(dt.year(), 2023);
    }

    #[test]
    fn names_differing_in_case_are_refused() {
        let t = TempDir::new("zw-case");
        let z = t.file("a.zip");
        zip_of(
            &z,
            &[
                ("readme.txt", b"lower"),
                ("README.TXT", b"UPPER"),
                ("x.txt", b"xxxxx"),
            ],
        );
        let before = std::fs::read(&z).unwrap();
        let r = go(
            &z,
            &[Change::Delete {
                inner: "readme.txt".into(),
            }],
        );
        assert_eq!(r, Err(E_DUPLICATE_NAMES));
        assert_eq!(std::fs::read(&z).unwrap(), before, "unchanged");
        // A change that does not touch them still works.
        go(
            &z,
            &[Change::Delete {
                inner: "x.txt".into(),
            }],
        )
        .unwrap();
        assert_eq!(names(&z), ["readme.txt", "README.TXT"]);
    }

    /// The name the panel shows for the stored entry `stored` among `entries` (files).
    fn shown_name(entries: &[&str], stored: &str) -> String {
        let flat: Vec<(&str, bool)> = entries.iter().map(|e| (*e, e.ends_with('/'))).collect();
        let at = entries.iter().position(|e| *e == stored).unwrap();
        let ix = crate::archive::index::from_raw_for_tests(&flat);
        let parent = match stored.trim_end_matches('/').rsplit_once('/') {
            Some((p, _)) => p.replace('/', "\\"),
            None => String::new(),
        };
        let w: Vec<u16> = parent.encode_utf16().collect();
        let e = ix
            .list(&w)
            .unwrap()
            .iter()
            .find(|e| e.locator == crate::archive::Locator::Zip(at))
            .unwrap();
        String::from_utf16_lossy(&e.entry.name)
    }

    #[test]
    fn delete_takes_the_entry_shown_under_that_name() {
        // `A.TXT` clashes with `a.txt` and is shown as `A (2).TXT`; the stored
        // `A (2).TXT` is shown under yet another name.
        let t = TempDir::new("zw-shown-delete");
        let z = t.file("a.zip");
        let stored = ["a.txt", "A.TXT", "A (2).TXT"];
        zip_of(
            &z,
            &[
                ("a.txt", b"lower"),
                ("A.TXT", b"UPPER"),
                ("A (2).TXT", b"real two"),
            ],
        );
        assert_eq!(shown_name(&stored, "A.TXT"), "A (2).TXT");
        go(
            &z,
            &[Change::Delete {
                inner: "A (2).TXT".into(),
            }],
        )
        .unwrap();
        assert_eq!(names(&z), ["a.txt", "A (2).TXT"]);
        assert_eq!(read_entry(&z, "A (2).TXT").unwrap(), b"real two");
        assert_eq!(read_entry(&z, "a.txt").unwrap(), b"lower");
    }

    #[test]
    fn delete_of_a_shown_clash_name_without_the_real_one_still_deletes() {
        // Only `a.txt` and `A.TXT`: deleting the row `A (2).TXT` deletes `A.TXT`.
        let t = TempDir::new("zw-shown-delete2");
        let z = t.file("a.zip");
        zip_of(&z, &[("a.txt", b"lower"), ("A.TXT", b"UPPER")]);
        go(
            &z,
            &[Change::Delete {
                inner: "A (2).TXT".into(),
            }],
        )
        .unwrap();
        assert_eq!(names(&z), ["a.txt"]);
    }

    #[test]
    fn delete_tree_of_a_folder_keeps_a_file_of_the_same_name() {
        let t = TempDir::new("zw-tree-clash");
        let z = t.file("a.zip");
        zip_of(&z, &[("x", b"file x"), ("x/y", b"y"), ("other.txt", b"o")]);
        go(
            &z,
            &[Change::DeleteTree {
                inner: "x".into(),
                keep_special: false,
            }],
        )
        .unwrap();
        assert_eq!(names(&z), ["x", "other.txt"]);
        assert_eq!(read_entry(&z, "x").unwrap(), b"file x");
        // The file, shown as `x (2)`, is deleted by that name.
        go(
            &z,
            &[Change::Delete {
                inner: "x (2)".into(),
            }],
        )
        .unwrap();
        assert_eq!(
            names(&z),
            ["x", "other.txt"],
            "no `x (2)` now: nothing to do"
        );
    }

    #[test]
    fn a_folder_takes_its_hidden_ds_store_along() {
        let t = TempDir::new("zw-ds-store");
        let z = t.file("a.zip");
        zip_of(
            &z,
            &[
                ("d/f.txt", b"f"),
                ("d/.DS_Store", b"mac"),
                ("__MACOSX/d/._f.txt", b"fork"),
            ],
        );
        go(
            &z,
            &[Change::RenameTree {
                from: "d".into(),
                to: "e".into(),
            }],
        )
        .unwrap();
        assert_eq!(names(&z), ["e/f.txt", "e/.DS_Store", "__MACOSX/d/._f.txt"]);
        go(
            &z,
            &[Change::DeleteTree {
                inner: "e".into(),
                keep_special: false,
            }],
        )
        .unwrap();
        assert_eq!(names(&z), ["__MACOSX/d/._f.txt"]);
    }

    #[test]
    fn rename_of_a_file_shown_under_a_clash_name_renames_that_file() {
        let t = TempDir::new("zw-shown-rename");
        let z = t.file("a.zip");
        zip_of(&z, &[("x", b"file x"), ("x/y", b"y")]);
        go(
            &z,
            &[Change::Rename {
                from: "x (2)".into(),
                to: "z".into(),
            }],
        )
        .unwrap();
        assert_eq!(names(&z), ["z", "x/y"]);
        assert_eq!(read_entry(&z, "z").unwrap(), b"file x");
    }

    #[test]
    fn a_file_added_into_a_folder_shown_under_another_name_goes_into_that_folder() {
        // `d` and `D` are files (shown `d`, `D (2)`), so the folder `D (2)` is shown under
        // another name; adding into the shown folder must add into the stored one.
        let t = TempDir::new("zw-shown-folder");
        let z = t.file("a.zip");
        let stored = ["d", "D", "D (2)/f.txt"];
        zip_of(&z, &[("d", b"d"), ("D", b"D"), ("D (2)/f.txt", b"f")]);
        let ix = crate::archive::index::from_raw_for_tests(&[
            ("d", false),
            ("D", false),
            ("D (2)/f.txt", false),
        ]);
        let folder = ix
            .list(&[])
            .unwrap()
            .iter()
            .find(|e| e.entry.is_dir())
            .map(|e| String::from_utf16_lossy(&e.entry.name))
            .unwrap();
        assert_ne!(folder, "D (2)", "{stored:?}: the folder is shown renamed");
        let s = src(&t, "n.txt", b"new");
        go(
            &z,
            &[Change::AddFile {
                inner: format!("{folder}\\n.txt"),
                source: s,
                mtime: 0,
                attrs: 0,
            }],
        )
        .unwrap();
        assert_eq!(read_entry(&z, "D (2)/n.txt").unwrap(), b"new");
    }

    #[test]
    fn identical_names_are_refused() {
        // Two entries named a.txt: the reader shows one, a rewrite would drop the other.
        let t = TempDir::new("zw-dup");
        let z = t.file("a.zip");
        zip_of(&z, &[("a.txt", b"one"), ("b.txt", b"bbb")]);
        // Rename b.txt to a.txt in place (same length) in both headers.
        let mut bytes = std::fs::read(&z).unwrap();
        for i in 0..bytes.len() - 5 {
            if &bytes[i..i + 5] == b"b.txt" {
                bytes[i] = b'a';
            }
        }
        std::fs::write(&z, &bytes).unwrap();
        let r = go(
            &z,
            &[Change::AddDir {
                inner: "New".into(),
            }],
        );
        assert_eq!(r, Err(E_DUPLICATE_NAMES));
        assert_eq!(std::fs::read(&z).unwrap(), bytes, "unchanged");
    }

    #[test]
    fn identical_names_are_refused_when_our_own_count_cannot_be_read() {
        // As above, with a comment holding what looks like an end record whose count says
        // "see Zip64" without a Zip64 locator: our own reading of the count gives up.
        let t = TempDir::new("zw-dup-nocount");
        let z = t.file("a.zip");
        let mut w = zip::ZipWriter::new(std::fs::File::create(&z).unwrap());
        let mut fake = b"PK\x05\x06".to_vec();
        fake.extend([0u8; 6]);
        fake.extend([0xFF, 0xFF]);
        fake.extend([0u8; 10]);
        w.set_raw_comment(fake.into_boxed_slice()).unwrap();
        for (name, data) in [("a.txt", b"one"), ("b.txt", b"bbb")] {
            w.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap();
        let mut bytes = std::fs::read(&z).unwrap();
        for i in 0..bytes.len() - 5 {
            if &bytes[i..i + 5] == b"b.txt" {
                bytes[i] = b'a';
            }
        }
        std::fs::write(&z, &bytes).unwrap();
        let file = std::fs::File::open(&z).unwrap();
        assert_eq!(cd_entry_count(&file, bytes.len() as u64), None);
        drop(file);
        let r = go(
            &z,
            &[Change::AddDir {
                inner: "New".into(),
            }],
        );
        assert_eq!(r, Err(E_DUPLICATE_NAMES));
        assert_eq!(std::fs::read(&z).unwrap(), bytes, "unchanged");
    }

    #[test]
    fn a_read_only_zip_is_not_changed() {
        let t = TempDir::new("zw-ro");
        let z = t.file("a.zip");
        zip_of(&z, &[("a.txt", b"a")]);
        let before = std::fs::read(&z).unwrap();
        crate::archive::extract::tests_set_attributes(&z, 0x1);
        let got = go(&z, &[Change::AddDir { inner: "d".into() }]);
        crate::archive::extract::tests_set_attributes(&z, 0x80);
        assert_eq!(got, Err(crate::archive::E_FILE_READ_ONLY));
        assert_eq!(std::fs::read(&z).unwrap(), before);
        assert!(no_temp_left(&t.0));
    }
}
