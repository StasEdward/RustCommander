//! Read-only access to archives (zip, 7z, tar, tar.gz/bz2/xz) so a panel can browse them
//! like folders and the copy engine can extract from them.

pub mod cache;
pub mod extract;
pub mod index;
pub mod names;
mod sevenz_reader;
mod tar_reader;
mod zip_reader;

pub use cache::index_for;
pub use index::{ArchiveIndex, IndexEntry, LinkKind, Locator, build_index};

use crate::path::WPath;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Zip,
    SevenZ,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
}

/// Archive errors as HRESULTs (customer bit set), next to the copy engine's own codes.
pub const E_NOT_ARCHIVE: i32 = 0xA000_0010_u32 as i32;
pub const E_UNSUPPORTED: i32 = 0xA000_0011_u32 as i32;
pub const E_ENCRYPTED: i32 = 0xA000_0012_u32 as i32;
pub const E_DAMAGED: i32 = 0xA000_0013_u32 as i32;
/// Something would write into an archive (move out of it, copy into it, rename, delete).
pub const E_READ_ONLY: i32 = 0xA000_0015_u32 as i32;
/// The archive file changed on disk after it was read.
pub const E_CHANGED: i32 = 0xA000_0016_u32 as i32;

/// User-facing text for an archive error code; None for other codes.
pub fn error_text(hr: i32) -> Option<&'static str> {
    Some(match hr {
        E_NOT_ARCHIVE => "Not an archive, or a format that is not supported",
        E_UNSUPPORTED => "The archive uses a compression method that is not supported",
        E_ENCRYPTED => "Encrypted archives are not supported yet",
        E_DAMAGED => "The archive is damaged",
        E_READ_ONLY => "Archives are read-only",
        E_CHANGED => "The archive changed on disk; open it again",
        extract::E_LINK_NOT_COPIED => "Symbolic link inside the archive, not copied",
        _ => return None,
    })
}

/// The format of a file Enter should open as a folder, from its name alone (longest
/// extension first, case-insensitive). Zip-based documents (.jar, .docx…) are not listed.
pub fn detect_by_name(name: &[u16]) -> Option<Format> {
    const EXTS: &[(&str, Format)] = &[
        (".tar.bz2", Format::TarBz2),
        (".tar.gz", Format::TarGz),
        (".tar.xz", Format::TarXz),
        (".tbz2", Format::TarBz2),
        (".tbz", Format::TarBz2),
        (".tgz", Format::TarGz),
        (".txz", Format::TarXz),
        (".tar", Format::Tar),
        (".zip", Format::Zip),
        (".7z", Format::SevenZ),
    ];
    let name = String::from_utf16_lossy(name).to_ascii_lowercase();
    EXTS.iter()
        .find(|(ext, _)| name.len() > ext.len() && name.ends_with(ext))
        .map(|&(_, f)| f)
}

/// The format of a file from its first bytes, whatever its name (Ctrl+PgDn). A gzip,
/// bzip2 or xz stream counts only if it decompresses to a tar.
pub fn detect_by_content(path: &WPath) -> Option<Format> {
    use std::io::Read;
    let mut file = open_read(path).ok()?;
    let mut head = [0u8; 512];
    let n = read_full(&mut file, &mut head);
    let head = &head[..n];
    if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") {
        return Some(Format::Zip);
    }
    if head.starts_with(&[b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C]) {
        return Some(Format::SevenZ);
    }
    if is_tar_header(head) {
        return Some(Format::Tar);
    }
    // Compressed streams: look at the first 512 bytes they produce.
    let file = open_read(path).ok()?;
    let inner = |mut r: Box<dyn Read>| {
        let mut block = [0u8; 512];
        let n = read_full(&mut r, &mut block);
        is_tar_header(&block[..n])
    };
    if head.starts_with(&[0x1F, 0x8B]) {
        return inner(Box::new(flate2::read::GzDecoder::new(file))).then_some(Format::TarGz);
    }
    if head.starts_with(b"BZh") {
        return inner(Box::new(bzip2::read::BzDecoder::new(file))).then_some(Format::TarBz2);
    }
    if head.starts_with(&[0xFD, b'7', b'z', b'X', b'Z', 0x00]) {
        let reader = lzma_rust2::XzReader::new(file, false);
        return inner(Box::new(reader)).then_some(Format::TarXz);
    }
    None
}

/// (size, last write time) of the file at `path`.
pub(crate) fn file_stamp(path: &WPath) -> Result<(u64, std::time::SystemTime), i32> {
    let md = open_read(path)
        .and_then(|f| f.metadata())
        .map_err(|e| io_hr(&e))?;
    Ok((md.len(), md.modified().map_err(|e| io_hr(&e))?))
}

/// An empty tar has no header, only zero blocks, so content alone cannot tell it from
/// any file of zeros: it is recognized when the name says tar (`x.tar`, `x.tar.gz`...)
/// and the (decompressed) data starts with a zero block or is empty.
pub fn detect_empty_tar(path: &WPath) -> Option<Format> {
    use std::io::Read;
    let name = path.as_wide().rsplit(|&c| c == u16::from(b'\\')).next()?;
    let format = detect_by_name(name)?;
    let file = std::io::BufReader::new(open_read(path).ok()?);
    let mut r: Box<dyn Read> = match format {
        Format::Tar => Box::new(file),
        Format::TarGz => Box::new(flate2::read::GzDecoder::new(file)),
        Format::TarBz2 => Box::new(bzip2::read::BzDecoder::new(file)),
        Format::TarXz => Box::new(lzma_rust2::XzReader::new(file, false)),
        Format::Zip | Format::SevenZ => return None,
    };
    let mut block = [0u8; 512];
    let n = read_full(&mut r, &mut block);
    let zeros = (n == 0 || n == 512) && block[..n].iter().all(|&b| b == 0);
    zeros.then_some(format)
}

/// Splits a panel path into (archive file, path inside it) when it points into an archive:
/// a `known` archive (entered with Ctrl+PgDn, or restored) is a prefix, or a component has
/// an archive extension and `is_file` confirms it is a file. A path with no such component
/// never calls `is_file`.
pub fn split_location(
    path: &WPath,
    known: &[WPath],
    is_file: &dyn Fn(&WPath) -> bool,
) -> Option<(WPath, Vec<u16>)> {
    const SEP: u16 = b'\\' as u16;
    let wide = path.as_wide();
    let upper = |s: &[u16]| String::from_utf16_lossy(s).to_uppercase();
    for k in known {
        let kw = k.as_wide();
        if wide.len() >= kw.len() && upper(&wide[..kw.len()]) == upper(kw) {
            if wide.len() == kw.len() {
                return Some((k.clone(), Vec::new()));
            }
            if wide[kw.len()] == SEP {
                return Some((k.clone(), wide[kw.len() + 1..].to_vec()));
            }
        }
    }
    let mut start = 0;
    for (i, &c) in wide
        .iter()
        .enumerate()
        .chain(std::iter::once((wide.len(), &SEP)))
    {
        if c != SEP {
            continue;
        }
        let component = &wide[start..i];
        start = i + 1;
        if detect_by_name(component).is_none() {
            continue;
        }
        let candidate = WPath::parse_wide(&wide[..i])?;
        if is_file(&candidate) {
            let inner = wide.get(i + 1..).unwrap_or_default().to_vec();
            return Some((candidate, inner));
        }
    }
    None
}

/// Opens a file for reading through the `\\?\` form, so long paths work.
pub(crate) fn open_read(path: &WPath) -> std::io::Result<std::fs::File> {
    let wide = path.to_extended();
    let os = String::from_utf16_lossy(&wide[..wide.len().saturating_sub(1)]);
    std::fs::File::open(os)
}

/// HRESULT for an I/O error (HRESULT_FROM_WIN32 of the OS code, E_FAIL without one).
pub(crate) fn io_hr(e: &std::io::Error) -> i32 {
    match e.raw_os_error() {
        Some(code) if code > 0 => (0x8007_0000_u32 | (code as u32 & 0xFFFF)) as i32,
        _ => 0x8000_4005_u32 as i32,
    }
}

/// FILETIME (UTC) for Unix seconds; 0 for dates before 1601 or unknown.
pub(crate) fn unix_to_filetime(secs: i64) -> u64 {
    const EPOCH_DIFF: i64 = 11_644_473_600;
    u64::try_from(secs.saturating_add(EPOCH_DIFF))
        .map(|s| s.saturating_mul(10_000_000))
        .unwrap_or(0)
}

/// FILETIME (UTC) for a local date and time as stored in zip (DOS) headers; 0 when the
/// date is invalid.
#[cfg(windows)]
pub(crate) fn local_to_filetime(y: u16, mo: u8, d: u8, h: u8, mi: u8, s: u8) -> u64 {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime};
    let local = SYSTEMTIME {
        wYear: y,
        wMonth: u16::from(mo),
        wDay: u16::from(d),
        wHour: u16::from(h),
        wMinute: u16::from(mi),
        wSecond: u16::from(s),
        ..Default::default()
    };
    let mut utc = SYSTEMTIME::default();
    let mut ft = FILETIME::default();
    // SAFETY: plain conversions between stack structs; None = the current time zone.
    unsafe {
        if TzSpecificLocalTimeToSystemTime(None, &local, &mut utc).is_err()
            || SystemTimeToFileTime(&utc, &mut ft).is_err()
        {
            return 0;
        }
    }
    (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
}

#[cfg(not(windows))]
pub(crate) fn local_to_filetime(_: u16, _: u8, _: u8, _: u8, _: u8, _: u8) -> u64 {
    0
}

/// Reads until `buf` is full or the stream ends (errors count as the end).
fn read_full(r: &mut dyn std::io::Read, buf: &mut [u8]) -> usize {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) | Err(_) => break,
            Ok(k) => n += k,
        }
    }
    n
}

/// A 512-byte tar header: the "ustar" magic, or (old V7 tar) a valid header checksum.
fn is_tar_header(b: &[u8]) -> bool {
    if b.len() < 512 {
        return false;
    }
    if &b[257..262] == b"ustar" {
        return true;
    }
    let stored = std::str::from_utf8(&b[148..156])
        .ok()
        .map(|s| s.trim_matches(|c: char| c == '\0' || c == ' '))
        .and_then(|s| u32::from_str_radix(s, 8).ok());
    let Some(stored) = stored else {
        return false;
    };
    let sum: u32 = b[..512]
        .iter()
        .enumerate()
        .map(|(i, &x)| {
            if (148..156).contains(&i) {
                32
            } else {
                u32::from(x)
            }
        })
        .sum();
    sum == stored && b[0] != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("sc-arc-detect-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    fn wpath(p: &std::path::Path) -> WPath {
        WPath::parse(&p.to_string_lossy()).unwrap()
    }

    fn tar_bytes() -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_ustar();
        h.set_size(3);
        h.set_cksum();
        b.append_data(&mut h, "a.txt", &b"abc"[..]).unwrap();
        b.into_inner().unwrap()
    }

    #[test]
    fn detect_by_name_longest_match() {
        assert_eq!(detect_by_name(&w("a.tar.gz")), Some(Format::TarGz));
        assert_eq!(detect_by_name(&w("A.TGZ")), Some(Format::TarGz));
        assert_eq!(detect_by_name(&w("a.tar.bz2")), Some(Format::TarBz2));
        assert_eq!(detect_by_name(&w("a.tbz")), Some(Format::TarBz2));
        assert_eq!(detect_by_name(&w("a.tar.xz")), Some(Format::TarXz));
        assert_eq!(detect_by_name(&w("a.txz")), Some(Format::TarXz));
        assert_eq!(detect_by_name(&w("a.tar")), Some(Format::Tar));
        assert_eq!(detect_by_name(&w("a.zip")), Some(Format::Zip));
        assert_eq!(detect_by_name(&w("a.7Z")), Some(Format::SevenZ));
        assert_eq!(detect_by_name(&w("a.gz")), None);
        assert_eq!(detect_by_name(&w("a.jar")), None);
        assert_eq!(detect_by_name(&w("a.docx")), None);
        assert_eq!(detect_by_name(&w("zip")), None);
    }

    #[test]
    fn detect_by_content_sniffs() {
        // A zip under another name.
        let zp = temp("x.bin");
        {
            let mut z = zip::ZipWriter::new(std::fs::File::create(&zp).unwrap());
            z.start_file("a.txt", zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(b"hello").unwrap();
            z.finish().unwrap();
        }
        assert_eq!(detect_by_content(&wpath(&zp)), Some(Format::Zip));
        // A plain tar.
        let tp = temp("t.dat");
        std::fs::write(&tp, tar_bytes()).unwrap();
        assert_eq!(detect_by_content(&wpath(&tp)), Some(Format::Tar));
        // gzip of a tar → TarGz; gzip of plain text → not an archive.
        let gz = |data: &[u8], name: &str| {
            let p = temp(name);
            let mut e = flate2::write::GzEncoder::new(
                std::fs::File::create(&p).unwrap(),
                flate2::Compression::default(),
            );
            e.write_all(data).unwrap();
            e.finish().unwrap();
            p
        };
        assert_eq!(
            detect_by_content(&wpath(&gz(&tar_bytes(), "g1"))),
            Some(Format::TarGz)
        );
        assert_eq!(detect_by_content(&wpath(&gz(b"just text", "g2"))), None);
        // bzip2 and xz of a tar.
        let bp = temp("b1");
        {
            let mut e = bzip2::write::BzEncoder::new(
                std::fs::File::create(&bp).unwrap(),
                bzip2::Compression::default(),
            );
            e.write_all(&tar_bytes()).unwrap();
            e.finish().unwrap();
        }
        assert_eq!(detect_by_content(&wpath(&bp)), Some(Format::TarBz2));
        let xp = temp("x1");
        {
            let mut e = lzma_rust2::XzWriter::new(
                std::fs::File::create(&xp).unwrap(),
                lzma_rust2::XzOptions::default(),
            )
            .unwrap();
            e.write_all(&tar_bytes()).unwrap();
            e.finish().unwrap();
        }
        assert_eq!(detect_by_content(&wpath(&xp)), Some(Format::TarXz));
        // 7z signature.
        let sp = temp("s1");
        std::fs::write(&sp, [b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C, 0, 4]).unwrap();
        assert_eq!(detect_by_content(&wpath(&sp)), Some(Format::SevenZ));
        // Text and a missing file.
        let txt = temp("t.txt");
        std::fs::write(&txt, "hello world").unwrap();
        assert_eq!(detect_by_content(&wpath(&txt)), None);
        assert_eq!(detect_by_content(&wpath(&temp("missing"))), None);
        let _ = std::fs::remove_dir_all(zp.parent().unwrap());
    }

    #[test]
    fn split_location_cases() {
        let p = |s: &str| WPath::parse(s).unwrap();
        let calls = std::cell::Cell::new(0);
        let files = |q: &WPath| {
            calls.set(calls.get() + 1);
            q.to_string_lossy().eq_ignore_ascii_case("C:\\x\\a.zip")
        };
        // A plain folder path never touches the disk.
        assert_eq!(split_location(&p("C:\\x\\sub"), &[], &files), None);
        assert_eq!(calls.get(), 0);
        // An archive by extension, confirmed as a file.
        assert_eq!(
            split_location(&p("C:\\x\\a.zip\\in\\deep"), &[], &files),
            Some((p("C:\\x\\a.zip"), w("in\\deep")))
        );
        assert_eq!(
            split_location(&p("C:\\x\\a.zip"), &[], &files),
            Some((p("C:\\x\\a.zip"), w("")))
        );
        // A folder that only looks like an archive.
        assert_eq!(split_location(&p("C:\\y\\b.zip\\z"), &[], &files), None);
        // Known archives (Ctrl+PgDn on any file) match without the disk, case-insensitively.
        calls.set(0);
        let known = [p("C:\\d\\data.bin")];
        assert_eq!(
            split_location(&p("c:\\D\\DATA.BIN\\q"), &known, &files),
            Some((p("C:\\d\\data.bin"), w("q")))
        );
        assert_eq!(calls.get(), 0);
        assert_eq!(split_location(&p("C:\\d\\data.binx"), &known, &files), None);
    }

    #[test]
    fn error_texts_exist() {
        for hr in [
            E_NOT_ARCHIVE,
            E_UNSUPPORTED,
            E_ENCRYPTED,
            E_DAMAGED,
            E_READ_ONLY,
            E_CHANGED,
        ] {
            assert!(error_text(hr).is_some_and(|t| !t.is_empty()));
        }
        assert_eq!(error_text(0x8000_4005_u32 as i32), None);
    }
}
