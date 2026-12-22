//! Read-only access to archives (zip, 7z, tar, tar.gz/bz2/xz, rar) so a panel can browse them
//! like folders and the copy engine can extract from them.

pub mod cache;
pub mod change;
pub mod extract;
pub mod gate;
pub mod index;
pub mod names;
pub mod pack;
mod rar_extract;
mod rar_reader;
mod sevenz_reader;
mod sevenz_write;
mod streams;
mod swap;
mod tar_raw;
mod tar_reader;
mod tar_write;
pub mod write;
mod zip_reader;
pub mod zip_write;

pub use cache::{cached_index, forget_password, index_for};
pub use index::{ArchiveIndex, IndexEntry, LinkKind, Locator, build_index};
pub use sevenz_reader::SevenBlocks;

use crate::path::WPath;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Zip,
    SevenZ,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    Rar,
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
/// The archive (names or the file) is encrypted and no password was given.
pub const E_PASSWORD_REQUIRED: i32 = 0xA000_0017_u32 as i32;
pub const E_WRONG_PASSWORD: i32 = 0xA000_0018_u32 as i32;
/// The format cannot tell a wrong password from damaged data.
pub const E_WRONG_PASSWORD_OR_DAMAGED: i32 = 0xA000_0019_u32 as i32;
/// The archive has entries with one name (or names differing only in case) that a change
/// would touch or lose: it is not changed.
pub const E_DUPLICATE_NAMES: i32 = 0xA000_001C_u32 as i32;
/// The archive file has the read-only attribute.
pub const E_FILE_READ_ONLY: i32 = 0xA000_0020_u32 as i32;
/// Data follows the end of the archive: a rewrite would lose it.
pub const E_TRAILING_DATA: i32 = 0xA000_0021_u32 as i32;
/// A new or renamed entry would get the name of another one: the archive is not changed.
pub const E_NAME_TAKEN: i32 = 0xA000_0022_u32 as i32;
/// Nothing in the archive tells whether the password is right: what a wrong one would encrypt
/// or unpack is lost, so it is not changed.
pub const E_PASSWORD_UNCHECKED: i32 = 0xA000_0023_u32 as i32;
/// A volume of a multi-volume archive is not there (callers add its name when they know it).
pub const E_VOLUME_MISSING: i32 = 0xA000_001A_u32 as i32;
pub const E_MEMORY_LIMIT: i32 = 0xA000_001B_u32 as i32;
/// The archive's list of contents is larger than we read (too many entries, too many
/// bytes of names or headers): a hostile archive would exhaust memory.
pub const E_TOO_LARGE: i32 = 0xA000_001D_u32 as i32;
/// A file packed with Move changed between the plan and the packing: it is kept.
pub const E_SOURCE_CHANGED: i32 = 0xA000_001E_u32 as i32;
/// Writing a new archive failed for a reason of the writer, not of the disk.
pub const E_PACK_FAILED: i32 = 0xA000_001F_u32 as i32;

/// A password typed for an archive: the UTF-8 bytes, wiped from memory when the last copy
/// goes away, never shown by `Debug`.
#[derive(Clone)]
pub struct Password(std::sync::Arc<Secret>);

struct Secret(Vec<u8>);

impl Drop for Secret {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

impl Password {
    pub fn new(text: &str) -> Password {
        Password(std::sync::Arc::new(Secret(text.as_bytes().to_vec())))
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0.0
    }
}

/// The bytes to try as a zip password, the first first. Zip keeps no word on how its
/// password was encoded: UTF-8 (what this app and newer tools write), then, for a password
/// beyond ASCII, the ANSI and the OEM code pages of Windows, which older tools used.
pub fn zip_passwords(password: &Password) -> Vec<Vec<u8>> {
    let utf8 = password.bytes().to_vec();
    let mut out = vec![utf8.clone()];
    let Ok(text) = std::str::from_utf8(&utf8) else {
        return out;
    };
    if text.is_ascii() {
        return out;
    }
    for code_page in windows_code_pages() {
        if let Some(bytes) = encoded(text, code_page)
            && !out.contains(&bytes)
        {
            out.push(bytes);
        }
    }
    out
}

#[cfg(windows)]
fn windows_code_pages() -> [u32; 2] {
    use windows::Win32::Globalization::{GetACP, GetOEMCP};
    // SAFETY: no preconditions.
    unsafe { [GetACP(), GetOEMCP()] }
}

#[cfg(not(windows))]
fn windows_code_pages() -> [u32; 0] {
    []
}

/// `text` in the code page `code_page`, or None if some character is not in it.
#[cfg(windows)]
pub fn encoded(text: &str, code_page: u32) -> Option<Vec<u8>> {
    use windows::Win32::Globalization::{WC_NO_BEST_FIT_CHARS, WideCharToMultiByte};
    const CP_UTF8: u32 = 65001;
    if code_page == CP_UTF8 {
        return Some(text.as_bytes().to_vec());
    }
    let wide: Vec<u16> = text.encode_utf16().collect();
    let mut lost = windows::core::BOOL(0);
    // SAFETY: the buffers live for the calls; the first call only measures.
    unsafe {
        let len = WideCharToMultiByte(
            code_page,
            WC_NO_BEST_FIT_CHARS,
            &wide,
            None,
            None,
            Some(&mut lost),
        );
        if len <= 0 || lost.as_bool() {
            return None;
        }
        let mut out = vec![0u8; len as usize];
        let n = WideCharToMultiByte(
            code_page,
            WC_NO_BEST_FIT_CHARS,
            &wide,
            Some(&mut out),
            None,
            Some(&mut lost),
        );
        (n == len && !lost.as_bool()).then_some(out)
    }
}

impl PartialEq for Password {
    fn eq(&self, other: &Password) -> bool {
        self.bytes() == other.bytes()
    }
}

impl Eq for Password {}

impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Password(***)")
    }
}

/// User-facing text for an archive error code; None for other codes.
pub fn error_text(hr: i32) -> Option<&'static str> {
    Some(match hr {
        E_NOT_ARCHIVE => "Not an archive, or a format that is not supported",
        E_UNSUPPORTED => "The archive uses a compression or storage method that is not supported",
        E_ENCRYPTED => "This kind of encryption is not supported",
        E_DAMAGED => "The archive is damaged",
        E_READ_ONLY => "RAR archives are read-only",
        E_CHANGED => "The archive changed on disk; open it again",
        E_DUPLICATE_NAMES => {
            "The archive has several entries with this name (or names differing only in case); it was not changed"
        }
        E_FILE_READ_ONLY => "The archive file is read-only; it was not changed",
        E_TRAILING_DATA => "The archive has data after its end; it was not changed",
        E_NAME_TAKEN => "The archive already has an entry with this name; it was not changed",
        E_PASSWORD_UNCHECKED => {
            "The password cannot be checked against this archive; it was not changed"
        }
        E_PASSWORD_REQUIRED => "Password required",
        E_WRONG_PASSWORD => "Wrong password",
        E_WRONG_PASSWORD_OR_DAMAGED => "Wrong password or the archive is damaged",
        E_VOLUME_MISSING => "A volume of the archive is missing",
        E_MEMORY_LIMIT => "Needs more memory than allowed (dictionary over 4 GB)",
        E_TOO_LARGE => "The archive lists more entries than can be read",
        E_SOURCE_CHANGED => "The file changed while it was packed: it was not deleted",
        E_PACK_FAILED => "The archive could not be written",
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
        (".rar", Format::Rar),
    ];
    let name = String::from_utf16_lossy(name).to_ascii_lowercase();
    EXTS.iter()
        .find(|(ext, _)| name.len() > ext.len() && name.ends_with(ext))
        .map(|&(_, f)| f)
        .or_else(|| rar_volume_of(&name).then_some(Format::Rar))
}

/// An old-style RAR volume name: `x.r00` to `x.r99`.
fn rar_volume_of(lower: &str) -> bool {
    let b = lower.as_bytes();
    b.len() > 4
        && b[b.len() - 4] == b'.'
        && b[b.len() - 3] == b'r'
        && b[b.len() - 2].is_ascii_digit()
        && b[b.len() - 1].is_ascii_digit()
}

/// The format of a file from its first bytes, whatever its name (Ctrl+PgDn). A gzip,
/// bzip2 or xz stream counts only if it decompresses to a tar.
pub fn detect_by_content(path: &WPath) -> Option<Format> {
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
    // RAR 1.5-4 and RAR 5/7 by their signatures. RAR 1.3's 4-byte one is too weak on its
    // own: only when the name says .rar.
    if let Some(sig) = rars::detect_archive_family(&head[..head.len().min(8)]) {
        let named_rar = path
            .as_wide()
            .rsplit(|&c| c == u16::from(b'\\'))
            .next()
            .is_some_and(|name| {
                String::from_utf16_lossy(name)
                    .to_ascii_lowercase()
                    .ends_with(".rar")
            });
        if sig.family != rars::ArchiveFamily::Rar13 || named_rar {
            return Some(Format::Rar);
        }
    }
    if is_tar_header(head) {
        return Some(Format::Tar);
    }
    // Compressed streams: look at the first 512 bytes they produce.
    let file = open_read(path).ok()?;
    let format = if head.starts_with(&[0x1F, 0x8B]) {
        Format::TarGz
    } else if head.starts_with(b"BZh") {
        Format::TarBz2
    } else if head.starts_with(&[0xFD, b'7', b'z', b'X', b'Z', 0x00]) {
        Format::TarXz
    } else {
        return None;
    };
    let mut block = [0u8; 512];
    let n = read_full(&mut streams::Input::open(file, format), &mut block);
    is_tar_header(&block[..n]).then_some(format)
}

/// What identifies an archive for its password and temp copies: for a RAR volume, the
/// first volume of its set (`x.part3.rar` -> `x.part1.rar`, `x.r01` -> `x.rar`), so every
/// volume of a set shares them; any other archive is itself.
pub fn set_key(archive: &WPath) -> WPath {
    let name = archive
        .as_wide()
        .rsplit(|&c| c == u16::from(b'\\'))
        .next()
        .unwrap_or(&[]);
    if detect_by_name(name) != Some(Format::Rar) {
        return archive.clone();
    }
    let first = rar_reader::first_volume(std::path::Path::new(&archive.to_string_lossy()));
    WPath::parse(&first.to_string_lossy()).unwrap_or_else(|| archive.clone())
}

/// A RAR dictionary size as text ("8 GB"); None when unknown (0).
pub fn dictionary_text(bytes: u64) -> Option<String> {
    (bytes > 0).then(|| format!("{} GB", (bytes + (1 << 29)) >> 30))
}

/// The memory-limit error with the dictionary the archive asks for, when known.
pub fn memory_limit_text(max_dictionary: u64) -> String {
    match dictionary_text(max_dictionary) {
        Some(size) => format!("Needs more memory than allowed (dictionary of {size})"),
        None => "Needs more memory than allowed (dictionary over 4 GB)".to_string(),
    }
}

/// Runs a reader on untrusted archive data; a panic in it (a decoder bug a hostile
/// archive can reach) is reported as a damaged archive instead of ending the program.
pub fn guarded<T>(f: impl FnOnce() -> Result<T, i32>) -> Result<T, i32> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(Err(E_DAMAGED))
}

/// What tells one version of a file from another without reading it: an index, a temp
/// copy or a planned change is valid only while the archive file has the same stamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileStamp {
    pub size: u64,
    pub modified: std::time::SystemTime,
    /// The file system's change time (FILETIME): it moves on every write and every change
    /// of the file's metadata, setting the last write time back included, and no program
    /// sets it. It catches a file written anew with its old size and date put back, and
    /// another file put in its place. 0 where the volume does not keep it (FAT).
    pub changed: u64,
}

/// The stamp of the file at `path`.
pub(crate) fn file_stamp(path: &WPath) -> Result<FileStamp, i32> {
    let file = open_read(path).map_err(|e| io_hr(&e))?;
    let md = file.metadata().map_err(|e| io_hr(&e))?;
    Ok(FileStamp {
        size: md.len(),
        modified: md.modified().map_err(|e| io_hr(&e))?,
        changed: change_time(&file),
    })
}

/// The change time of an open file; 0 when it cannot be read (the stamp then rests on
/// size and date, as it would on a volume without one).
#[cfg(windows)]
fn change_time(file: &std::fs::File) -> u64 {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandleEx,
    };
    let mut info = FILE_BASIC_INFO::default();
    // SAFETY: the handle is the open file's and stays valid for the call; `info` is the
    // struct this class fills, with its size passed along.
    let read = unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileBasicInfo,
            (&mut info as *mut FILE_BASIC_INFO).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if read.is_ok() {
        info.ChangeTime as u64
    } else {
        0
    }
}

#[cfg(not(windows))]
fn change_time(_: &std::fs::File) -> u64 {
    0
}

/// A RAR self-extractor: an `.exe`/`.sfx` with a RAR 1.5+ signature in its first 8 MiB
/// (Ctrl+PgDn only; Enter runs an `.exe`). A RAR 1.3 hit there is ignored: its 4-byte
/// signature turns up by chance in large executables.
pub fn detect_sfx(path: &WPath) -> Option<Format> {
    use std::io::Read;
    let name = path.as_wide().rsplit(|&c| c == u16::from(b'\\')).next()?;
    let lower = String::from_utf16_lossy(name).to_ascii_lowercase();
    if !(lower.ends_with(".exe") || lower.ends_with(".sfx")) {
        return None;
    }
    let mut head = Vec::new();
    open_read(path)
        .ok()?
        .take(rars::SFX_SCAN_LIMIT as u64 + 16)
        .read_to_end(&mut head)
        .ok()?;
    let sig = rars::find_archive_start(&head, rars::SFX_SCAN_LIMIT)?;
    (sig.family != rars::ArchiveFamily::Rar13).then_some(Format::Rar)
}

/// An empty tar has no header, only zero blocks, so content alone cannot tell it from
/// any file of zeros: it is recognized when the name says tar (`x.tar`, `x.tar.gz`...)
/// and the (decompressed) data starts with a zero block or is empty.
pub fn detect_empty_tar(path: &WPath) -> Option<Format> {
    let name = path.as_wide().rsplit(|&c| c == u16::from(b'\\')).next()?;
    let format = detect_by_name(name)?;
    if matches!(format, Format::Zip | Format::SevenZ | Format::Rar) {
        return None;
    }
    let mut r = streams::Input::open(open_read(path).ok()?, format);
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
/// Read buffer of a pass through a whole archive front to back (a compressed tar, a 7z, a
/// rewrite of a zip). The default 8 KB means one `ReadFile` call per 8 KB: a zip rewrite,
/// which mostly copies, was 13% faster with this; listing a tar.gz and unpacking a 7z,
/// which wait on their decompressor, were the same (docs/metrics.md). Not for readers that
/// seek to an entry and read a little: a seek drops the buffer, and refilling a large one
/// there reads more than is wanted.
pub(crate) const PASS_BUFFER: usize = 256 << 10;

/// `path` opened for one pass from its start to its end, with a `PASS_BUFFER` buffer.
pub(crate) fn open_pass(path: &WPath) -> std::io::Result<std::io::BufReader<std::fs::File>> {
    Ok(std::io::BufReader::with_capacity(
        PASS_BUFFER,
        open_read(path)?,
    ))
}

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

/// Whether the process with this id may still be running, for telling the temp files of
/// a run that crashed (named with its id) from those of a run still using them. Only a
/// process that is known to be gone counts as gone: one that cannot be opened (another
/// user's, a protected one) or queried is taken as running, so its files are left alone.
#[cfg(windows)]
pub fn process_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: plain call; the handle it gives is closed below.
    let h = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(h) => h,
        Err(e) => return alive_after_open_error(e.code().0),
    };
    let mut code = 0u32;
    // SAFETY: `h` is a valid process handle and `code` a writable u32; the handle is
    // closed once.
    let queried = unsafe {
        let ok = GetExitCodeProcess(h, &mut code).is_ok();
        let _ = CloseHandle(h);
        ok
    };
    !queried || code == STILL_ACTIVE.0 as u32
}

#[cfg(not(windows))]
pub fn process_alive(_pid: u32) -> bool {
    true
}

/// After `OpenProcess` failed: only "invalid parameter" says there is no such process.
fn alive_after_open_error(hr: i32) -> bool {
    const E_INVALID_PARAMETER: i32 = 0x8007_0057_u32 as i32;
    hr != E_INVALID_PARAMETER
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
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn a_process_that_cannot_be_opened_counts_as_running() {
        const E_ACCESS_DENIED: i32 = 0x8007_0005_u32 as i32;
        const E_INVALID_PARAMETER: i32 = 0x8007_0057_u32 as i32;
        assert!(process_alive(std::process::id()));
        assert!(!process_alive(u32::MAX - 3), "no process has this id");
        // Another user's or a protected process: it is there, we may not look at it.
        assert!(alive_after_open_error(E_ACCESS_DENIED));
        assert!(!alive_after_open_error(E_INVALID_PARAMETER));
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

    /// A RAR test fixture (see `tests/data/rar/NOTICE.md`).
    pub(crate) fn rar_fixture(name: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("data")
            .join("rar")
            .join(name)
    }

    #[test]
    fn detect_by_name_rar() {
        for n in ["x.rar", "X.PART3.RAR", "x.r00", "x.r17"] {
            assert_eq!(detect_by_name(&w(n)), Some(Format::Rar), "{n}");
        }
        for n in ["x.r1", "x.rarx", "x.r000", "rar", "x.rr0"] {
            assert_eq!(detect_by_name(&w(n)), None, "{n}");
        }
    }

    #[test]
    fn detect_by_content_rar() {
        let dir = rar_fixture("");
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let name = e.file_name().to_string_lossy().to_lowercase();
            if name.ends_with(".rar") || name.ends_with(".r00") {
                assert_eq!(
                    detect_by_content(&wpath(&e.path())),
                    Some(Format::Rar),
                    "{name}"
                );
            }
        }
        // RAR 1.3's 4-byte signature counts only when the name says .rar.
        let mut old = b"RE~^".to_vec();
        old.extend_from_slice(&[0u8; 60]);
        let bin = temp("old13.bin");
        std::fs::write(&bin, &old).unwrap();
        assert_eq!(detect_by_content(&wpath(&bin)), None);
        let rar = temp("old13.rar");
        std::fs::write(&rar, &old).unwrap();
        assert_eq!(detect_by_content(&wpath(&rar)), Some(Format::Rar));
    }

    #[test]
    fn set_key_is_the_first_volume() {
        let k = |s: &str| set_key(&WPath::parse(s).unwrap()).to_string();
        assert_eq!(k(r"C:\x\a.part2.rar"), r"C:\x\a.part1.rar");
        assert_eq!(k(r"C:\x\a.part1.rar"), r"C:\x\a.part1.rar");
        assert_eq!(k(r"C:\x\old.r01"), r"C:\x\old.rar");
        assert_eq!(k(r"C:\x\plain.rar"), r"C:\x\plain.rar");
        assert_eq!(k(r"C:\x\a.zip"), r"C:\x\a.zip");
    }

    #[test]
    fn memory_text_names_the_dictionary() {
        assert_eq!(
            memory_limit_text(8 << 30),
            "Needs more memory than allowed (dictionary of 8 GB)"
        );
        assert_eq!(
            memory_limit_text(6 << 29),
            "Needs more memory than allowed (dictionary of 3 GB)"
        );
        assert_eq!(
            memory_limit_text(0),
            "Needs more memory than allowed (dictionary over 4 GB)",
            "size unknown"
        );
    }

    #[test]
    fn a_panic_in_a_reader_is_damage() {
        assert_eq!(guarded(|| Ok(5)), Ok(5));
        assert_eq!(guarded::<()>(|| Err(E_UNSUPPORTED)), Err(E_UNSUPPORTED));
        let hit: Result<(), i32> = guarded(|| panic!("a hostile archive"));
        assert_eq!(hit, Err(E_DAMAGED));
    }

    #[test]
    fn password_debug_hides_text() {
        let p = Password::new("hunter2");
        assert!(!format!("{p:?}").contains("hunter2"));
        assert_eq!(p.bytes(), b"hunter2");
        assert_eq!(p, Password::new("hunter2"));
        assert_ne!(p, Password::new("hunter3"));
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
            E_DUPLICATE_NAMES,
            E_NAME_TAKEN,
            E_PASSWORD_UNCHECKED,
            E_PASSWORD_REQUIRED,
            E_WRONG_PASSWORD,
            E_WRONG_PASSWORD_OR_DAMAGED,
            E_VOLUME_MISSING,
            E_MEMORY_LIMIT,
            E_TOO_LARGE,
        ] {
            assert!(error_text(hr).is_some_and(|t| !t.is_empty()));
        }
        assert_eq!(error_text(0x8000_4005_u32 as i32), None);
    }
}
