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
use std::collections::HashMap;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::sync::atomic::Ordering;

/// A symbolic link inside an archive is listed but never extracted.
pub const E_LINK_NOT_COPIED: i32 = 0xA000_0014_u32 as i32;

/// Bytes moved per read/write; pause and cancel are checked between chunks.
pub const CHUNK: usize = 256 << 10;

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
    let entry = index.get(inner).ok_or(E_NOT_FOUND)?;
    check_extractable(entry)?;
    match entry.locator {
        Locator::Zip(i) => {
            let file = open_read(archive).map_err(|e| io_hr(&e))?;
            let mut za = zip::ZipArchive::new(BufReader::new(file)).map_err(|_| E_DAMAGED)?;
            let mut f = za.by_index(i).map_err(|e| map_zip_err(&e))?;
            write_entry(&mut f, entry, archive, dst, ctl, counters)
        }
        Locator::Tar { data_offset, .. } if index.format == Format::Tar => {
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
        Locator::Tar { ordinal, .. } => {
            let mut tar = tar::Archive::new(tar_reader::open_stream(archive, index.format)?);
            let mut entries = tar.entries().map_err(|_| E_DAMAGED)?;
            let ordinal = usize::try_from(ordinal).map_err(|_| E_DAMAGED)?;
            let mut e = entries
                .nth(ordinal)
                .ok_or(E_DAMAGED)?
                .map_err(|_| E_DAMAGED)?;
            write_entry(&mut e, entry, archive, dst, ctl, counters)
        }
        Locator::SevenZ(i) => {
            let mut result = Err(E_DAMAGED);
            for_each_7z(
                archive,
                &|l| (*l == Locator::SevenZ(i)).then_some(0),
                &mut |_, r| {
                    result = write_entry(r, entry, archive, dst, ctl, counters);
                    Ok(false)
                },
            )?;
            result
        }
        Locator::Missing | Locator::Folder => Err(E_DAMAGED),
    }
}

/// HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND): no such entry in the archive.
const E_NOT_FOUND: i32 = 0x8007_0002_u32 as i32;

/// Refuses entries that are never written: folders, links, encrypted data.
fn check_extractable(entry: &IndexEntry) -> Result<(), i32> {
    if matches!(entry.link, Some(LinkKind::Symlink(_))) {
        return Err(E_LINK_NOT_COPIED);
    }
    if entry.encrypted {
        return Err(E_ENCRYPTED);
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

/// One pass over a 7z archive, mapping each decoded entry back to its file index.
fn for_each_7z(
    archive: &WPath,
    wanted: &dyn Fn(&Locator) -> Option<usize>,
    f: &mut dyn FnMut(usize, &mut dyn Read) -> Result<bool, i32>,
) -> Result<(), i32> {
    let file = BufReader::new(open_read(archive).map_err(|e| io_hr(&e))?);
    #[cfg(test)]
    STREAM_OPENS.with(|n| n.set(n.get() + 1));
    let mut reader = sevenz_rust2::ArchiveReader::new(file, sevenz_rust2::Password::empty())
        .map_err(|e| sevenz_reader::map_err(&e))?;
    // The decoder hands out entries by reference; find each one's index by name and by
    // how many earlier entries had the same name.
    let mut by_name: HashMap<(String, usize), usize> = HashMap::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for (i, e) in reader.archive().files.iter().enumerate() {
        let k = seen.entry(e.name.clone()).or_insert(0);
        by_name.insert((e.name.clone(), *k), i);
        *k += 1;
    }
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut failure = None;
    reader
        .for_each_entries(|e, r| {
            let k = seen.entry(e.name.clone()).or_insert(0);
            let index = by_name.get(&(e.name.clone(), *k)).copied();
            *k += 1;
            let Some(item) = index.and_then(|i| wanted(&Locator::SevenZ(i))) else {
                return Ok(true);
            };
            match f(item, r) {
                Ok(go_on) => Ok(go_on),
                Err(hr) => {
                    failure = Some(hr);
                    Ok(false)
                }
            }
        })
        .map_err(|e| sevenz_reader::map_err(&e))?;
    failure.map_or(Ok(()), Err)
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
    let result =
        stream(src, out, size, ctl, counters).and_then(|out| finish(out, entry, archive, &dst_str));
    if result.is_err() {
        let done = counters.file_done.swap(0, Ordering::Relaxed);
        counters.bytes_done.fetch_sub(done, Ordering::Relaxed);
        let _ = std::fs::remove_file(&dst_str);
    }
    result
}

/// Copies exactly `size` bytes from `src` into `out` in chunks, honouring pause and cancel.
fn stream(
    src: &mut dyn Read,
    mut out: std::fs::File,
    size: u64,
    ctl: &Control,
    counters: &Counters,
) -> Result<std::fs::File, i32> {
    let mut buf = vec![0u8; CHUNK];
    let mut written = 0u64;
    loop {
        if !ctl.wait_if_paused() || ctl.is_cancelled() {
            return Err(E_ABORTED);
        }
        let n = match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(E_DAMAGED),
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

/// Date, Mark of the Web and attributes, in an order that leaves a read-only file
/// writable until its last step.
fn finish(out: std::fs::File, entry: &IndexEntry, archive: &WPath, dst: &str) -> Result<(), i32> {
    let mtime = entry.entry.mtime;
    if mtime > 0 {
        out.set_modified(filetime_to_system(mtime))
            .map_err(|e| io_hr(&e))?;
    }
    out.sync_data().ok();
    drop(out);
    if let Ok(zone) = std::fs::read(format!("{}:Zone.Identifier", os_path(archive))) {
        std::fs::write(format!("{dst}:Zone.Identifier"), zone).map_err(|e| io_hr(&e))?;
    }
    let keep = entry.entry.attrs & (ATTR_READONLY | ATTR_HIDDEN | ATTR_SYSTEM);
    if keep != 0 {
        set_attributes(dst, keep)?;
    }
    Ok(())
}

fn filetime_to_system(ft: u64) -> std::time::SystemTime {
    const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;
    let unix = std::time::UNIX_EPOCH;
    if ft >= EPOCH_DIFF_100NS {
        unix + std::time::Duration::from_nanos((ft - EPOCH_DIFF_100NS) * 100)
    } else {
        unix.checked_sub(std::time::Duration::from_nanos(
            (EPOCH_DIFF_100NS - ft) * 100,
        ))
        .unwrap_or(unix)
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

/// One pass over the archive in its stored order, for formats that can only be read
/// front to back (compressed tar, solid 7z). `wanted` picks the entries to hand to `f`
/// (by locator); `f` gets the item number and the entry's data, and returns false to stop.
pub fn for_each_in_order(
    archive: &WPath,
    index: &ArchiveIndex,
    wanted: &dyn Fn(&Locator) -> Option<usize>,
    f: &mut dyn FnMut(usize, &mut dyn Read) -> Result<bool, i32>,
) -> Result<(), i32> {
    match index.format {
        Format::SevenZ => for_each_7z(archive, wanted, f),
        Format::Zip => {
            let file = open_read(archive).map_err(|e| io_hr(&e))?;
            let mut za = zip::ZipArchive::new(BufReader::new(file)).map_err(|_| E_DAMAGED)?;
            for i in 0..za.len() {
                let Some(item) = wanted(&Locator::Zip(i)) else {
                    continue;
                };
                let mut entry = za.by_index(i).map_err(|e| map_zip_err(&e))?;
                if !f(item, &mut entry)? {
                    break;
                }
            }
            Ok(())
        }
        _ => {
            #[cfg(test)]
            STREAM_OPENS.with(|n| n.set(n.get() + 1));
            let mut tar = tar::Archive::new(tar_reader::open_stream(archive, index.format)?);
            for (ordinal, e) in tar.entries().map_err(|_| E_DAMAGED)?.enumerate() {
                let mut e = e.map_err(|_| E_DAMAGED)?;
                let locator = Locator::Tar {
                    ordinal: ordinal as u64,
                    data_offset: e.raw_file_position(),
                };
                if let Some(item) = wanted(&locator)
                    && !f(item, &mut e)?
                {
                    break;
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::index::tests::{TempDir, make_zip, tar_tree, w, wpath};
    use crate::archive::{E_DAMAGED, build_index};
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn index_of(p: &std::path::Path) -> ArchiveIndex {
        build_index(&wpath(p), &AtomicBool::new(false)).unwrap()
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

    #[test]
    fn encrypted_entry_is_refused() {
        let ix = crate::archive::index::from_raw(
            crate::archive::Format::Zip,
            vec![crate::archive::index::RawEntry {
                name: "s.txt".into(),
                kind: crate::archive::index::RawKind::File,
                size: 1,
                mtime: 0,
                attrs: 0,
                locator: Locator::Zip(0),
                encrypted: true,
            }],
        );
        let t = TempDir::new("x-enc");
        let dst = t.file("s.txt");
        let r = extract_entry(
            &wpath(&t.file("none.zip")),
            &ix,
            &w("s.txt"),
            &wpath(&dst),
            &Control::default(),
            &Counters::default(),
        );
        assert_eq!(r, Err(crate::archive::E_ENCRYPTED));
    }
}
