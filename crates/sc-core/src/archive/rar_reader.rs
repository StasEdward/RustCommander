//! Catalogue reader for RAR archives (RAR 1.3 to 7) and their volume sets, with passwords.
//!
//! `rars` reads headers only; the archive identity is the file the user entered, and the
//! volume set is found from it here (`rars` parses volume names but does not look for
//! files on disk).

use super::index::{Locator, RawEntry, RawKind};
use super::{
    E_DAMAGED, E_MEMORY_LIMIT, E_PASSWORD_REQUIRED, E_UNSUPPORTED, E_VOLUME_MISSING,
    E_WRONG_PASSWORD, Password,
};
use crate::copy::file::E_ABORTED;
use crate::entry::{ATTR_ARCHIVE, ATTR_HIDDEN, ATTR_READONLY, ATTR_SYSTEM};
use crate::path::WPath;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Limits on every read (spec "Limits"): a tiny hostile archive must not allocate gigabytes.
const MAX_HEADERS: u64 = 1_000_000;
const MAX_HEADER_BYTES: u64 = 256 << 20;
const MAX_DICTIONARY: u64 = 4 << 30;
/// More volumes than any real set has: stop looking.
const MAX_VOLUMES: usize = 10_000;

/// A parsed RAR archive or volume set, kept with its index so extraction does not parse
/// the headers again for every file.
pub(crate) struct RarSet {
    /// The volumes read, in order (one for a plain archive).
    pub volumes: Vec<WPath>,
    pub archives: Vec<rars::Archive>,
    /// The first volume that should follow but is not there.
    pub missing: Option<WPath>,
    /// Stored names of the members in index order (`Locator::Rar`), for matching the
    /// entries a volume pass hands out.
    pub names: Vec<Vec<u8>>,
    /// The names are encrypted: once they decrypt, the password is known to be right.
    pub headers_encrypted: bool,
    /// Every encrypted RAR5 member carries a real (non-zero) password check value, so a
    /// wrong password is caught before decoding.
    pub check_values: bool,
    /// Per member (index order): its data is encrypted.
    pub encrypted: Vec<bool>,
    /// A solid archive or set.
    pub solid: bool,
    /// The missing volume comes before the ones read (entered from a later volume): a
    /// solid set cannot be decoded without it.
    pub missing_start: bool,
}

/// What the listing learned besides the entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RarInfo {
    pub headers_encrypted: bool,
    pub solid: bool,
    pub volumes: Vec<WPath>,
    pub missing_volume: Option<WPath>,
    /// The largest RAR5/7 dictionary a member uses (0 for older formats).
    pub max_dictionary: u64,
}

/// Read options with the limits and, if given, the password.
pub(crate) fn read_options(password: Option<&Password>) -> rars::ArchiveReadOptions<'_> {
    let mut o = rars::ArchiveReadOptions::new()
        .with_max_header_count(MAX_HEADERS)
        .with_max_header_bytes(MAX_HEADER_BYTES)
        .with_max_rar50_dictionary_bytes(MAX_DICTIONARY);
    o.password = password.map(Password::bytes);
    o
}

/// `map_err` for extracting a member: a bad password or a checksum failure means what the
/// archive lets us know. With encrypted names the password is proven right (they
/// decrypted), so it is damage; with real RAR5 check values a wrong password is caught
/// first, so a later checksum failure is damage; otherwise it may be either.
pub(crate) fn map_err_for(e: &rars::Error, set: &RarSet, member_encrypted: bool) -> i32 {
    let hr = map_err(e);
    // A solid set read from a later volume: its data depends on the volume that is not there.
    if set.solid && set.missing_start && matches!(hr, E_DAMAGED | E_UNSUPPORTED) {
        return E_VOLUME_MISSING;
    }
    // Data decrypted with a wrong password is garbage: it fails as a bad checksum or as
    // any other decoding damage.
    if hr != E_WRONG_PASSWORD && !(hr == E_DAMAGED && member_encrypted) {
        return hr;
    }
    if set.headers_encrypted {
        E_DAMAGED
    } else if set.check_values {
        if hr == E_WRONG_PASSWORD {
            E_WRONG_PASSWORD
        } else {
            E_DAMAGED
        }
    } else {
        super::E_WRONG_PASSWORD_OR_DAMAGED
    }
}

/// A `rars` error as one of our HRESULTs.
pub(crate) fn map_err(e: &rars::Error) -> i32 {
    use rars::ErrorKind as K;
    let root = e.root_cause();
    match e.kind() {
        K::PasswordRequired => E_PASSWORD_REQUIRED,
        K::BadPassword => E_WRONG_PASSWORD,
        K::Cancelled => E_ABORTED,
        K::ResourceLimit if matches!(root, rars::Error::Rar50DictionaryLimitExceeded { .. }) => {
            E_MEMORY_LIMIT
        }
        K::UnsupportedFormat | K::UnsupportedFeature => E_UNSUPPORTED,
        K::InvalidArchive if matches!(root, rars::Error::MissingVolume) => E_VOLUME_MISSING,
        K::Io => std::error::Error::source(root)
            .and_then(|s| s.downcast_ref::<std::io::Error>())
            .map_or(0x8000_4005_u32 as i32, super::io_hr),
        _ => E_DAMAGED,
    }
}

fn std_path(p: &WPath) -> PathBuf {
    PathBuf::from(p.to_string_lossy())
}

fn wpath_of(p: &Path) -> Option<WPath> {
    WPath::parse(&p.to_string_lossy())
}

/// Runs `f` with a `rars` cancellation token that is cancelled once `stop` says so (the
/// job's own cancel, read on the calling thread). `f` runs on a worker thread while this
/// one watches; the worker's channel closes however it ends, so a panic in `f` is noticed
/// at once and goes on here (for `guarded` to catch) instead of leaving a watcher waiting.
fn with_cancel<T: Send>(
    stop: &dyn Fn() -> bool,
    f: impl FnOnce(&rars::ReadCancellation) -> T + Send,
) -> T {
    use std::sync::mpsc::RecvTimeoutError;
    let token = rars::ReadCancellation::new();
    std::thread::scope(|s| {
        let (tx, rx) = std::sync::mpsc::channel();
        let token = &token;
        let worker = s.spawn(move || {
            let _ = tx.send(f(token));
        });
        loop {
            match rx.recv_timeout(std::time::Duration::from_millis(50)) {
                Ok(result) => return result,
                Err(RecvTimeoutError::Timeout) => {
                    if stop() {
                        token.cancel();
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    let payload: Box<dyn std::any::Any + Send> = match worker.join() {
                        Err(p) => p,
                        Ok(()) => Box::new("the archive reader ended without a result"),
                    };
                    std::panic::resume_unwind(payload);
                }
            }
        }
    })
}

/// The first volume of the set `entered` belongs to (itself for a plain archive).
pub(crate) fn first_volume(entered: &Path) -> PathBuf {
    let Some(vn) = rars::volume_name::parse(entered) else {
        return entered.to_path_buf();
    };
    match (vn.naming, vn.index) {
        (_, Some(0)) | (_, None) => entered.to_path_buf(),
        (rars::volume_name::VolumeNaming::Part, Some(_)) => {
            rars::volume_name::part_style(entered, 0, vn.width).unwrap_or_else(|| entered.into())
        }
        (rars::volume_name::VolumeNaming::Old, Some(_)) => {
            // The `.rar` file is volume 0; keep the case of the entered extension.
            let upper = entered
                .extension()
                .is_some_and(|e| e.to_string_lossy().starts_with('R'));
            entered.with_extension(if upper { "RAR" } else { "rar" })
        }
    }
}

/// Opens the archive or volume set `entered` belongs to. Volumes are read in order until
/// the set ends or a volume is missing (later volumes are not looked for). Reading stops
/// (`E_ABORTED`) once `stop` says so.
pub(crate) fn open_set(
    entered: &WPath,
    password: Option<&Password>,
    stop: &dyn Fn() -> bool,
) -> Result<RarSet, i32> {
    with_cancel(stop, |token| {
        // The password only for encrypted names: rars also checks it against encrypted
        // files while parsing, and a wrong one must not hide a listing it is not needed for
        // (it is checked again when a file is extracted).
        let open = |p: &Path| {
            let plain = read_options(None).with_cancellation(token);
            match rars::ArchiveReader::read_path_with_options(p, plain) {
                Err(e) if e.kind() == rars::ErrorKind::PasswordRequired && password.is_some() => {
                    let opts = read_options(password).with_cancellation(token);
                    rars::ArchiveReader::read_path_with_options(p, opts)
                }
                other => other,
            }
        };
        let entered_p = std_path(entered);
        let first = first_volume(&entered_p);
        let mut missing = None;
        let missing_start = first != entered_p && !first.exists();
        let start = if missing_start {
            missing = wpath_of(&first);
            entered_p.clone()
        } else {
            first.clone()
        };
        let head = open(&start).map_err(|e| map_err(&e))?;
        let mut volumes = vec![wpath_of(&start).ok_or(E_DAMAGED)?];
        let mut archives = vec![head];
        if archives[0].is_volume() {
            let start_index = rars::volume_name::parse(&start)
                .and_then(|v| v.index)
                .unwrap_or(0);
            for i in start_index + 1..MAX_VOLUMES {
                let last = archives.last().expect("one archive at least");
                if last.has_next_volume() == Some(false) {
                    break;
                }
                let Some(next) = archives[0].volume_path(&first, i) else {
                    break;
                };
                if !next.exists() {
                    // RAR 1.3 volumes do not say whether another follows.
                    if last.has_next_volume().is_some() && missing.is_none() {
                        missing = wpath_of(&next);
                    }
                    break;
                }
                archives.push(open(&next).map_err(|e| map_err(&e))?);
                volumes.push(wpath_of(&next).ok_or(E_DAMAGED)?);
            }
        }
        Ok(RarSet {
            volumes,
            archives,
            missing,
            names: Vec::new(),
            headers_encrypted: false,
            check_values: false,
            encrypted: Vec::new(),
            solid: false,
            missing_start,
        })
    })
}

/// Lists the archive or volume set `path` belongs to.
pub(crate) fn read_rar(
    path: &WPath,
    password: Option<&Password>,
    cancel: &AtomicBool,
) -> Result<(Vec<RawEntry>, RarInfo, RarSet), i32> {
    let stop = || cancel.load(Ordering::Relaxed);
    let (set, members, incomplete) = open_listed(path, password, &stop)?;
    let mut raw: Vec<RawEntry> = members
        .iter()
        .enumerate()
        .map(|(i, m)| entry(i, m))
        .collect();
    for (name, fragment) in &incomplete {
        // The fragment that is there tells the name, size and date like a whole member.
        let mut e = match fragment {
            Some(m) => entry(0, m),
            None => RawEntry {
                name: plain_name(name),
                kind: RawKind::File,
                size: 0,
                mtime: 0,
                attrs: 0,
                locator: Locator::NeedsVolume,
                encrypted: false,
            },
        };
        e.locator = Locator::NeedsVolume;
        raw.push(e);
    }
    let max_dictionary = set
        .archives
        .iter()
        .filter_map(rars::Archive::as_rar50)
        .flat_map(|a| a.files())
        .filter_map(|f| f.decoded_compression_info().ok())
        .map(|c| c.dictionary_size)
        .max()
        .unwrap_or(0);
    let info = RarInfo {
        headers_encrypted: set.headers_encrypted,
        solid: set.archives.iter().any(rars::Archive::is_solid),
        volumes: set.volumes.clone(),
        missing_volume: set.missing.clone(),
        max_dictionary,
    };
    Ok((raw, info, set))
}

/// Opens the archive or set as it is listed: incomplete members (needing a missing
/// volume) are dropped and returned apart; the members in index order (`Locator::Rar`).
/// Extraction opens its own set this way (one per job or open) and drops it at the end,
/// so no volume stays open while an index sits in the cache.
#[allow(clippy::type_complexity)]
pub(crate) fn open_listed(
    path: &WPath,
    password: Option<&Password>,
    stop: &dyn Fn() -> bool,
) -> Result<
    (
        RarSet,
        Vec<rars::ArchiveMember>,
        Vec<(Vec<u8>, Option<rars::ArchiveMember>)>,
    ),
    i32,
> {
    let mut set = open_set(path, password, stop)?;
    // Members split into a missing volume (or starting in one) cannot be read: list them
    // apart and let the rest be read normally.
    let incomplete = if set.missing.is_some() {
        // Their fragments' headers, before they are dropped: name, size and date.
        let fragments: Vec<rars::ArchiveMember> =
            set.archives.iter().flat_map(|a| a.members()).collect();
        rars::drop_incomplete_members(&mut set.archives)
            .into_iter()
            .map(|m| {
                let found = fragments.iter().find(|f| f.meta.name == m.name).cloned();
                (m.name, found)
            })
            .collect()
    } else {
        Vec::new()
    };
    let members: Vec<rars::ArchiveMember> = if set.archives.len() > 1 || set.missing.is_some() {
        rars::volume_members(&set.archives).map_err(|e| map_err(&e))?
    } else {
        set.archives[0].members().collect()
    };
    if stop() {
        return Err(E_ABORTED);
    }
    set.names = members.iter().map(|m| m.meta.name.clone()).collect();
    let headers_encrypted = set.archives[0].has_encrypted_headers();
    // WinRAR 5.21 and older left the 8-byte password check zero (its 4-byte checksum
    // follows): rars then verifies by the data checksum, like RAR does.
    set.check_values = set.archives.iter().all(|a| {
        a.as_rar50().is_some_and(|a| {
            a.files()
                .filter_map(|f| f.encryption.as_ref())
                .all(|e| e.check_value.is_some_and(|c| c[..8] != [0u8; 8]))
        })
    });
    set.headers_encrypted = headers_encrypted;
    set.solid = set.archives.iter().any(rars::Archive::is_solid);
    set.encrypted = members.iter().map(|m| m.meta.is_encrypted).collect();
    Ok((set, members, incomplete))
}

/// One member as a raw index entry; `i` is its place in the (volume-folded) member list.
fn entry(i: usize, m: &rars::ArchiveMember) -> RawEntry {
    let meta = &m.meta;
    let name = if m.name_is_unicode() {
        let s = String::from_utf8_lossy(&meta.name).into_owned();
        s.strip_prefix('\u{FFFE}').map(str::to_string).unwrap_or(s)
    } else {
        decode_oem(&meta.name)
    };
    let kind = if meta.is_directory {
        RawKind::Dir
    } else if meta.is_redirection {
        match m.readable_redirection() {
            Some(r) => {
                let target = String::from_utf8_lossy(&r.target_name).into_owned();
                match r.redirection_type {
                    1..=3 => RawKind::Symlink(target),
                    4 | 5 => RawKind::HardLink(target),
                    _ => RawKind::Special,
                }
            }
            None => RawKind::Special,
        }
    } else if rars::output_links::is_legacy_symlink_member(meta) {
        RawKind::Symlink(String::new())
    } else {
        RawKind::File
    };
    let mtime = meta
        .modification_time()
        .map_or(0, |t| member_filetime(t.unix_seconds(), t.nanoseconds()));
    let attrs = match meta.attr_source() {
        rars::AttrSource::Dos => {
            (meta.file_attr as u32) & (ATTR_READONLY | ATTR_HIDDEN | ATTR_SYSTEM | ATTR_ARCHIVE)
        }
        rars::AttrSource::Unix if meta.file_attr & 0o222 == 0 => ATTR_READONLY,
        _ => 0,
    };
    RawEntry {
        name,
        kind,
        size: meta.unpacked_size,
        mtime,
        attrs,
        locator: Locator::Rar(i),
        encrypted: meta.is_encrypted,
    }
}

/// FILETIME (UTC) of a member's Unix time; 0 (no date) before 1601 or past what a
/// FILETIME holds. The values come from the archive: a hostile one must not overflow.
fn member_filetime(unix_seconds: i64, nanoseconds: u32) -> u64 {
    const EPOCH_DIFF: i64 = 11_644_473_600;
    unix_seconds
        .checked_add(EPOCH_DIFF)
        .and_then(|s| u64::try_from(s).ok())
        .and_then(|s| s.checked_mul(10_000_000))
        .and_then(|t| t.checked_add(u64::from(nanoseconds / 100)))
        .filter(|&t| t <= i64::MAX as u64)
        .unwrap_or(0)
}

/// A stored name whose encoding is not recorded: UTF-8 if it is valid, else OEM.
fn plain_name(bytes: &[u8]) -> String {
    std::str::from_utf8(bytes).map_or_else(|_| decode_oem(bytes), str::to_string)
}

/// Bytes in the OEM code page (legacy RAR names) as text.
#[cfg(windows)]
pub(crate) fn decode_oem(bytes: &[u8]) -> String {
    use windows::Win32::Globalization::{
        CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar,
    };
    if bytes.is_empty() {
        return String::new();
    }
    let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
    // SAFETY: `bytes` is a valid slice; the first call only measures.
    let n = unsafe { MultiByteToWideChar(CP_OEMCP, flags, bytes, None) };
    if n <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let mut out = vec![0u16; n as usize];
    // SAFETY: `out` holds the `n` code units measured above.
    let n = unsafe { MultiByteToWideChar(CP_OEMCP, flags, bytes, Some(&mut out)) };
    String::from_utf16_lossy(&out[..n.max(0) as usize])
}

#[cfg(not(windows))]
pub(crate) fn decode_oem(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::E_WRONG_PASSWORD_OR_DAMAGED;
    use crate::archive::tests::rar_fixture;
    use std::sync::atomic::AtomicBool;

    fn fx(name: &str) -> WPath {
        WPath::parse(&rar_fixture(name).to_string_lossy()).unwrap()
    }

    #[test]
    fn hostile_dates_give_no_date_instead_of_overflowing() {
        assert_eq!(member_filetime(0, 0), 116_444_736_000_000_000);
        assert_eq!(member_filetime(1, 500), 116_444_736_010_000_005);
        assert_eq!(member_filetime(-11_644_473_601, 0), 0, "before 1601");
        assert_eq!(member_filetime(i64::MAX, 999_999_999), 0);
        assert_eq!(member_filetime(i64::MIN, 0), 0);
        assert_eq!(member_filetime(1_844_674_407_370, 0), 0, "past what fits");
    }

    /// Runs `f` on a thread of its own and gives its result, or None if it is still
    /// running after 10 s (a hang).
    fn within_10s<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(std::time::Duration::from_secs(10)).ok()
    }

    #[test]
    fn with_cancel_returns_when_the_reader_panics() {
        let got = within_10s(|| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                with_cancel(&|| false, |_| -> u32 { panic!("a decoder bug") })
            }))
            .is_err()
        });
        assert_eq!(got, Some(true), "the panic comes through, nothing hangs");
    }

    #[test]
    fn with_cancel_cancels_the_reader_when_told_to_stop() {
        let got = within_10s(|| {
            let asked = std::sync::atomic::AtomicUsize::new(0);
            // The job's stop, read on the calling thread: true from its second look on.
            let stop = || asked.fetch_add(1, Ordering::Relaxed) >= 1;
            with_cancel(&stop, |token| {
                while !token.is_cancelled() {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                "cancelled"
            })
        });
        assert_eq!(got, Some("cancelled"));
    }

    #[test]
    fn with_cancel_gives_the_result() {
        assert_eq!(with_cancel(&|| false, |_| 7), 7);
    }

    fn list(name: &str, pw: Option<&str>) -> Result<(Vec<RawEntry>, RarInfo), i32> {
        let pw = pw.map(Password::new);
        read_rar(&fx(name), pw.as_ref(), &AtomicBool::new(false)).map(|(r, i, _)| (r, i))
    }

    fn files(raw: &[RawEntry]) -> Vec<(String, u64)> {
        raw.iter()
            .filter(|r| r.kind != RawKind::Dir)
            .map(|r| (r.name.clone(), r.size))
            .collect()
    }

    /// A temp copy of some fixtures, so tests can delete or touch volumes.
    pub(crate) fn temp_set(tag: &str, names: &[&str]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("sc-rar-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for n in names {
            std::fs::copy(rar_fixture(n), dir.join(n)).unwrap();
        }
        dir
    }

    #[test]
    fn lists_rar5_and_rar4() {
        let (raw, info) = list("compressed_text_rar300.rar", None).unwrap();
        assert_eq!(files(&raw).len(), 1);
        assert_eq!(files(&raw)[0].0, "text.txt");
        assert!(!info.solid && !info.headers_encrypted);
        let (raw, info) = list("solid.rar", None).unwrap();
        assert_eq!(files(&raw).len(), 2);
        assert!(info.solid);
        let (raw, _) = list("stored.rar", None).unwrap();
        assert!(!files(&raw).is_empty());
    }

    #[test]
    fn volume_set_opens_from_any_volume() {
        let one = files(&list("multivol.part1.rar", None).unwrap().0);
        assert_eq!(one, [("random_4k.bin".to_string(), 4096)]);
        for v in ["multivol.part2.rar", "multivol.part3.rar"] {
            let (raw, info) = list(v, None).unwrap();
            assert_eq!(files(&raw), one, "{v}");
            assert_eq!(info.volumes.len(), 3, "{v}");
            assert_eq!(info.missing_volume, None);
        }
        // Old style: .rar then .r00.
        let a = files(&list("multivol_oldnaming_rar300.rar", None).unwrap().0);
        let b = files(&list("multivol_oldnaming_rar300.r00", None).unwrap().0);
        assert_eq!(a, b);
        assert_eq!(a.len(), 1);
        // New style RAR 3.
        let c = files(
            &list("multivol_newnaming_rar300.part02.rar", None)
                .unwrap()
                .0,
        );
        assert_eq!(c, [("bigtext_64k.bin".to_string(), 65_536)]);
    }

    #[test]
    fn missing_volume_lists_the_rest() {
        let dir = temp_set(
            "missing",
            &["solid_multivol.part01.rar", "solid_multivol.part02.rar"],
        );
        let p = WPath::parse(&dir.join("solid_multivol.part01.rar").to_string_lossy()).unwrap();
        let (raw, info, _) = read_rar(&p, None, &AtomicBool::new(false)).unwrap();
        let missing = info.missing_volume.expect("a missing volume");
        assert!(
            missing
                .to_string()
                .to_lowercase()
                .ends_with("solid_multivol.part03.rar")
        );
        let names: Vec<String> = files(&raw).into_iter().map(|(n, _)| n).collect();
        assert!(names.contains(&"tiny.txt".to_string()), "{names:?}");
        // The file that goes on into the missing volumes is still listed, marked as such.
        let big = raw
            .iter()
            .find(|r| r.name == "bigtext_64k.bin")
            .expect("listed");
        assert_eq!(big.locator, Locator::NeedsVolume);
        assert_eq!(big.size, 65_536, "size from the fragment that is there");
        assert_ne!(big.mtime, 0, "date from the fragment that is there");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn header_encrypted_needs_password() {
        for name in ["header_encrypted.rar", "rar4_header_encrypted.rar"] {
            assert_eq!(list(name, None).err(), Some(E_PASSWORD_REQUIRED), "{name}");
            let wrong = list(name, Some("nope")).err();
            assert!(
                matches!(wrong, Some(E_WRONG_PASSWORD | E_WRONG_PASSWORD_OR_DAMAGED)),
                "{name}: {wrong:?}"
            );
            let (raw, info) = list(name, Some("password")).unwrap();
            assert!(!files(&raw).is_empty(), "{name}");
            assert!(info.headers_encrypted, "{name}");
        }
        assert_eq!(
            list("header_encrypted.rar", Some("nope")).err(),
            Some(E_WRONG_PASSWORD),
            "RAR5 has a password check value"
        );
    }

    #[test]
    fn plain_names_ignore_the_password() {
        // Only the data is encrypted: a wrong password must not stop the listing (it is
        // checked when a file is extracted).
        let (raw, info) = list("encrypted_members_multivol.part1.rar", Some("wrong")).unwrap();
        assert!(!info.headers_encrypted);
        assert_eq!(files(&raw).len(), 4);
    }

    #[test]
    fn encrypted_members_list_without_password() {
        let (raw, info) = list("rar4_mixed_visible_names_password.rar", None).unwrap();
        assert!(!info.headers_encrypted);
        let by_name = |n: &str| raw.iter().find(|r| r.name == n).unwrap().encrypted;
        assert!(!by_name("1File.txt"));
        assert!(by_name("2中文.txt"));
        assert!(by_name("3Sec.txt"));
    }

    #[test]
    fn links_classified() {
        let (raw, _) = list("flat_links.rar", None).unwrap();
        let kind = |n: &str| raw.iter().find(|r| r.name == n).unwrap().kind.clone();
        assert_eq!(kind("b/hard.txt"), RawKind::HardLink("c/target.txt".into()));
        assert_eq!(kind("b/copy.txt"), RawKind::HardLink("c/target.txt".into()));
        assert!(matches!(kind("a/sym.txt"), RawKind::Symlink(_)));
        assert_eq!(kind("c/target.txt"), RawKind::File);
    }

    #[test]
    fn solid_set_missing_its_start_reports_the_volume() {
        let set = |solid, missing_start| RarSet {
            volumes: Vec::new(),
            archives: Vec::new(),
            missing: WPath::parse(r"C:\x\s.part1.rar"),
            names: Vec::new(),
            headers_encrypted: false,
            check_values: false,
            encrypted: Vec::new(),
            solid,
            missing_start,
        };
        let damage = rars::Error::TooShort;
        assert_eq!(
            map_err_for(&damage, &set(true, true), false),
            E_VOLUME_MISSING
        );
        assert_eq!(map_err_for(&damage, &set(false, true), false), E_DAMAGED);
        assert_eq!(map_err_for(&damage, &set(true, false), false), E_DAMAGED);
    }

    #[test]
    fn limits_are_set() {
        let o = read_options(None);
        assert_eq!(o.max_header_count, Some(1_000_000));
        assert_eq!(o.max_header_bytes, Some(256 << 20));
        assert_eq!(o.rar50_dictionary_size_limit, Some(4 << 30));
        let pw = Password::new("x");
        assert_eq!(read_options(Some(&pw)).password, Some(&b"x"[..]));
    }

    #[test]
    fn oem_names_decode() {
        assert_eq!(decode_oem(b"abc"), "abc");
        let direct = {
            use windows::Win32::Globalization::{
                CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar,
            };
            let mut out = [0u16; 4];
            // SAFETY: valid input and output buffers.
            let n = unsafe {
                MultiByteToWideChar(
                    CP_OEMCP,
                    MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
                    &[0x81],
                    Some(&mut out),
                )
            };
            String::from_utf16_lossy(&out[..n as usize])
        };
        assert_eq!(decode_oem(&[0x81]), direct);
    }
}
