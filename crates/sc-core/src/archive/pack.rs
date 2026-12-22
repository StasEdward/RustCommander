//! Packing new archives (Alt+F5): the formats and levels the user picks, and the writer of
//! the formats that are written in one stream (7z, tar and the compressed tars). A zip is
//! packed by `zip_write` (`rewrite_with`), the way files are added into a zip.

use super::extract::ArchiveHr;
use super::streams::Output;
use super::{Format, Password, io_hr};
use crate::copy::file::{Control, Counters, E_ABORTED};
use crate::path::WPath;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};

/// An archive format that can be packed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PackFormat {
    #[default]
    Zip,
    SevenZ,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
}

impl PackFormat {
    /// In the order of the dialog.
    pub const ALL: [PackFormat; 6] = [
        PackFormat::Zip,
        PackFormat::SevenZ,
        PackFormat::Tar,
        PackFormat::TarGz,
        PackFormat::TarBz2,
        PackFormat::TarXz,
    ];

    /// Its name in the dialog, which is also its extension without the dot.
    pub fn name(self) -> &'static str {
        match self {
            PackFormat::Zip => "zip",
            PackFormat::SevenZ => "7z",
            PackFormat::Tar => "tar",
            PackFormat::TarGz => "tar.gz",
            PackFormat::TarBz2 => "tar.bz2",
            PackFormat::TarXz => "tar.xz",
        }
    }

    /// What the readers call it.
    fn archive_format(self) -> Format {
        match self {
            PackFormat::Zip => Format::Zip,
            PackFormat::SevenZ => Format::SevenZ,
            PackFormat::Tar => Format::Tar,
            PackFormat::TarGz => Format::TarGz,
            PackFormat::TarBz2 => Format::TarBz2,
            PackFormat::TarXz => Format::TarXz,
        }
    }

    /// Whether a compression level means anything.
    pub fn compresses(self) -> bool {
        self != PackFormat::Tar
    }

    /// Whether it can be encrypted.
    pub fn encrypts(self) -> bool {
        matches!(self, PackFormat::Zip | PackFormat::SevenZ)
    }
}

/// How hard to compress.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Level {
    Store,
    Fast,
    #[default]
    Normal,
    Maximum,
}

impl Level {
    pub const ALL: [Level; 4] = [Level::Store, Level::Fast, Level::Normal, Level::Maximum];

    pub fn name(self) -> &'static str {
        match self {
            Level::Store => "Store",
            Level::Fast => "Fast",
            Level::Normal => "Normal",
            Level::Maximum => "Maximum",
        }
    }

    /// Deflate's level of a zip entry; 0 is stored.
    pub fn zip(self) -> i64 {
        [0, 1, 6, 9][self as usize]
    }

    /// The level of gzip, bzip2 and xz; None: a plain tar.
    fn stream(self) -> Option<u32> {
        [None, Some(1), Some(6), Some(9)][self as usize]
    }

    /// The LZMA2 preset of a 7z; None: stored.
    fn lzma2(self) -> Option<u32> {
        [None, Some(1), Some(5), Some(9)][self as usize]
    }
}

/// What the dialog decided.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PackOptions {
    pub format: PackFormat,
    pub level: Level,
    /// zip and 7z only.
    pub password: Option<Password>,
}

/// `path` with its archive extension (one of the formats', or the last one) replaced by
/// `format`'s; a path without one gets it added.
pub fn with_extension(path: &str, format: PackFormat) -> String {
    let (dir, name) = match path.rfind(['\\', '/']) {
        Some(at) => path.split_at(at + 1),
        None => ("", path),
    };
    let lower = name.to_ascii_lowercase();
    let mut known: Vec<&str> = PackFormat::ALL.iter().map(|f| f.name()).collect();
    known.extend(["tgz", "tbz2", "txz"]);
    // The longest first: "x.tar.gz" is "x", not "x.tar".
    known.sort_by_key(|k| std::cmp::Reverse(k.len()));
    let stem = known
        .iter()
        .find(|k| lower.ends_with(&format!(".{k}")) && lower.len() > k.len() + 1)
        .map_or(name, |k| &name[..name.len() - k.len() - 1]);
    format!("{dir}{stem}.{}", format.name())
}

/// The format whose extension `path` ends in, if it ends in one (`.tgz`, `.tbz2` and `.txz`
/// too).
pub fn format_of_name(path: &str) -> Option<PackFormat> {
    let lower = path.to_ascii_lowercase();
    let short = [
        ("tgz", PackFormat::TarGz),
        ("tbz2", PackFormat::TarBz2),
        ("txz", PackFormat::TarXz),
    ];
    let mut known: Vec<(&str, PackFormat)> =
        PackFormat::ALL.iter().map(|f| (f.name(), *f)).collect();
    known.extend(short);
    known.sort_by_key(|k| std::cmp::Reverse(k.0.len()));
    known
        .into_iter()
        .find(|(ext, _)| lower.ends_with(&format!(".{ext}")))
        .map(|(_, f)| f)
}

/// One thing to pack: a file (with its source) or a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackItem {
    /// None for a folder.
    pub source: Option<WPath>,
    /// Its name in the archive, `\`-separated.
    pub inner: String,
    pub size: u64,
    /// FILETIME (UTC).
    pub mtime: u64,
    /// DOS attributes.
    pub attrs: u32,
}

/// Where a new archive is written before it is complete: next to `target`, with the
/// process id in its name, so that a crash leaves it beside, never over, the target.
pub fn temp_path(target: &WPath) -> WPath {
    match target.parent() {
        Some((dir, name)) => {
            let mut name = name;
            name.extend(format!(".rc-pack-{}.tmp", std::process::id()).encode_utf16());
            dir.join(&name)
        }
        None => target.clone(),
    }
}

/// Writes a new 7z or tar (plain or compressed) archive at `path`, which must not exist,
/// from `items` in their order. `counters` count the bytes read; pause and cancel are
/// checked between reads. A file that cannot be read fails the whole archive, with its
/// path. On any failure `path` is removed.
pub fn write_stream(
    path: &WPath,
    items: &[PackItem],
    options: &PackOptions,
    ctl: &Control,
    counters: &Counters,
) -> Result<(), (Option<WPath>, i32)> {
    write_stream_counting(path, items, options, ctl, counters, &AtomicU64::new(0))
}

/// `write_stream`, adding one to `files_done` as each file is packed.
pub fn write_stream_counting(
    path: &WPath,
    items: &[PackItem],
    options: &PackOptions,
    ctl: &Control,
    counters: &Counters,
    files_done: &AtomicU64,
) -> Result<(), (Option<WPath>, i32)> {
    let failed_on = std::cell::RefCell::new(None);
    let result = super::guarded(|| {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(os_path(path))
            .map_err(|e| io_hr(&e))?;
        let out = std::io::BufWriter::with_capacity(256 << 10, file);
        let sources = Sources {
            ctl,
            counters,
            failed_on: &failed_on,
            files_done,
        };
        let written = match options.format {
            PackFormat::SevenZ => write_7z(out, items, options, &sources),
            PackFormat::Zip => Err(super::E_UNSUPPORTED),
            tar => write_tar(out, items, tar, options.level, &sources),
        };
        written.and_then(|file| file.sync_all().map_err(|e| io_hr(&e)))
    });
    result.map_err(|hr| {
        let _ = std::fs::remove_file(os_path(path));
        (failed_on.into_inner(), hr)
    })
}

/// Opens and reads the sources for a writer, and keeps which one failed.
pub(crate) struct Sources<'a> {
    pub ctl: &'a Control,
    pub counters: &'a Counters,
    pub failed_on: &'a std::cell::RefCell<Option<WPath>>,
    pub files_done: &'a AtomicU64,
}

impl Sources<'_> {
    /// A reader of `source` that opens it at its first read, and counts it as packed then if
    /// `count`.
    pub(crate) fn reader(&self, source: &WPath, size: u64, count: bool) -> SourceFile<'_> {
        SourceFile {
            path: source.clone(),
            file: None,
            size,
            count,
            sources: self,
        }
    }

    /// The error a writer gave, as an HRESULT: what a source read carried, else the write's.
    pub(crate) fn hr(&self, e: &std::io::Error) -> i32 {
        e.get_ref()
            .and_then(|inner| inner.downcast_ref::<ArchiveHr>())
            .map_or_else(|| io_hr(e), |h| h.0)
    }
}

pub(crate) struct SourceFile<'a> {
    path: WPath,
    file: Option<std::fs::File>,
    size: u64,
    count: bool,
    sources: &'a Sources<'a>,
}

impl Read for SourceFile<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let s = self.sources;
        let fail = |hr: i32| {
            *s.failed_on.borrow_mut() = Some(self.path.clone());
            std::io::Error::other(ArchiveHr(hr))
        };
        if !s.ctl.wait_if_paused() || s.ctl.is_cancelled() {
            return Err(std::io::Error::other(ArchiveHr(E_ABORTED)));
        }
        if self.file.is_none() {
            let f = std::fs::File::open(os_path(&self.path)).map_err(|e| fail(io_hr(&e)))?;
            s.counters.file_total.store(self.size, Ordering::Relaxed);
            s.counters.file_done.store(0, Ordering::Relaxed);
            if self.count {
                s.files_done.fetch_add(1, Ordering::Relaxed);
            }
            self.file = Some(f);
        }
        let file = self.file.as_mut().expect("opened above");
        let n = file.read(buf).map_err(|e| fail(io_hr(&e)))?;
        s.counters.file_done.fetch_add(n as u64, Ordering::Relaxed);
        s.counters.bytes_done.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// The most bytes of one solid block of a 7z.
const SOLID_BLOCK: u64 = 256 << 20;

/// Consecutive runs of `sizes` of at most `cap` bytes each; one larger than `cap` alone.
fn solid_groups(sizes: &[u64], cap: u64) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let (mut start, mut held) = (0, 0u64);
    for (i, &size) in sizes.iter().enumerate() {
        if i > start && held + size > cap {
            out.push(start..i);
            (start, held) = (i, 0);
        }
        held += size;
    }
    if start < sizes.len() {
        out.push(start..sizes.len());
    }
    out
}

/// A 7z writer error as an HRESULT: one of the disk as it is (`io` makes it), anything
/// else as a failure to write, never as damage.
pub(crate) fn writer_error(e: sevenz_rust2::Error, io: &dyn Fn(&std::io::Error) -> i32) -> i32 {
    match e {
        sevenz_rust2::Error::Io(e, _) => io(&e),
        _ => super::E_PACK_FAILED,
    }
}

fn write_7z(
    out: Out,
    items: &[PackItem],
    options: &PackOptions,
    sources: &Sources<'_>,
) -> Result<std::fs::File, i32> {
    use sevenz_rust2::ArchiveWriter;
    let err7 = |e| writer_error(e, &|e| sources.hr(e));
    let mut w = ArchiveWriter::new(out).map_err(err7)?;
    let level = options.level.lzma2();
    w.set_content_methods(methods_7z(options.password.as_ref(), level));
    w.set_encrypt_header(options.password.is_some());
    push_items(&mut w, items, sources)?;
    let out = w.finish().map_err(|e| sources.hr(&e))?;
    out.into_file()
}

/// The coders of a new block: LZMA2 at `preset` (None: stored), encrypted with `password`.
pub(crate) fn methods_7z(
    password: Option<&Password>,
    preset: Option<u32>,
) -> Vec<sevenz_rust2::EncoderConfiguration> {
    use sevenz_rust2::EncoderMethod;
    use sevenz_rust2::encoder_options::{AesEncoderOptions, Lzma2Options};
    let mut methods = Vec::new();
    if let Some(p) = password {
        let text = zeroize::Zeroizing::new(String::from_utf8_lossy(p.bytes()).into_owned());
        methods.push(AesEncoderOptions::new(text.as_str().into()).into());
    }
    methods.push(match preset {
        Some(preset) => Lzma2Options::from_level(preset).into(),
        None => EncoderMethod::COPY.into(),
    });
    methods
}

/// Adds `items` to `w` with the coders set there.
pub(crate) fn push_items(
    w: &mut sevenz_rust2::ArchiveWriter<Out>,
    items: &[PackItem],
    sources: &Sources<'_>,
) -> Result<(), i32> {
    use sevenz_rust2::ArchiveEntry;
    let err7 = |e| writer_error(e, &|e| sources.hr(e));
    let entry = |item: &PackItem| {
        let name = item.inner.replace('\\', "/");
        let mut e = if item.source.is_some() {
            ArchiveEntry::new_file(&name)
        } else {
            ArchiveEntry::new_directory(&name)
        };
        e.has_last_modified_date = item.mtime != 0;
        e.last_modified_date = item.mtime.into();
        e.has_windows_attributes = true;
        e.windows_attributes = item.attrs & 0x27 | if item.source.is_none() { 0x10 } else { 0 };
        e
    };
    // Folders and empty files have no data; the rest goes into solid blocks of at most
    // `SOLID_BLOCK` bytes, so that one file is not behind gigabytes of others.
    let mut with_data = Vec::new();
    for item in items {
        match &item.source {
            Some(_) if item.size > 0 => with_data.push(item),
            source => {
                let mut e = entry(item);
                e.has_stream = false;
                w.push_archive_entry::<&[u8]>(e, None).map_err(err7)?;
                if source.is_some() {
                    sources.files_done.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
    let sizes: Vec<u64> = with_data.iter().map(|i| i.size).collect();
    for group in solid_groups(&sizes, SOLID_BLOCK) {
        let block = &with_data[group];
        let entries = block.iter().map(|i| entry(i)).collect();
        let readers = block
            .iter()
            .filter_map(|i| {
                let src = i.source.as_ref()?;
                Some(sevenz_rust2::SourceReader::new(
                    sources.reader(src, i.size, true),
                ))
            })
            .collect();
        w.push_archive_entries(entries, readers).map_err(err7)?;
    }
    Ok(())
}

fn write_tar(
    out: Out,
    items: &[PackItem],
    format: PackFormat,
    level: Level,
    sources: &Sources<'_>,
) -> Result<std::fs::File, i32> {
    let hr = |e: std::io::Error| sources.hr(&e);
    let out = Output::new(out, format.archive_format(), level.stream(), 1).map_err(hr)?;
    tar_into(out, items, sources)?
        .finish()
        .map_err(hr)?
        .into_file()
}

/// The header of a new entry, without its name and checksum.
pub(crate) fn entry_header(item: &PackItem) -> tar::Header {
    let mut header = tar::Header::new_gnu();
    let secs = (item.mtime / 10_000_000).saturating_sub(11_644_473_600);
    header.set_mtime(secs);
    if item.source.is_some() {
        header.set_entry_type(tar::EntryType::Regular);
        header.set_mode(if item.attrs & 1 != 0 { 0o444 } else { 0o644 });
        header.set_size(item.size);
    } else {
        header.set_entry_type(tar::EntryType::Directory);
        header.set_mode(0o755);
        header.set_size(0);
    }
    header
}

/// The tar of `items` written into `out`, which it gives back.
fn tar_into<W: Write>(out: W, items: &[PackItem], sources: &Sources<'_>) -> Result<W, i32> {
    let mut tar = tar::Builder::new(out);
    for item in items {
        let mut header = entry_header(item);
        let name = item.inner.replace('\\', "/");
        let written = match &item.source {
            Some(src) => {
                let data = sources.reader(src, item.size, false).take(item.size);
                // A file that shrank since it was planned: the declared size is filled.
                tar.append_data(&mut header, &name, ShortFill(data, item.size))
                    .inspect(|()| {
                        sources.files_done.fetch_add(1, Ordering::Relaxed);
                    })
            }
            None => tar.append_data(&mut header, format!("{name}/"), std::io::empty()),
        };
        written.map_err(|e| sources.hr(&e))?;
    }
    tar.into_inner().map_err(|e| sources.hr(&e))
}

/// A reader that gives zeros after its end, up to `.1` bytes in all: the size a tar
/// header declared must be written.
struct ShortFill<R>(R, u64);

impl<R: Read> Read for ShortFill<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.1 == 0 {
            return Ok(0);
        }
        let want = buf.len().min(usize::try_from(self.1).unwrap_or(usize::MAX));
        let mut n = self.0.read(&mut buf[..want])?;
        if n == 0 {
            n = want;
            buf[..n].fill(0);
        }
        self.1 -= n as u64;
        Ok(n)
    }
}

/// The archive file being written.
pub(crate) type Out = std::io::BufWriter<std::fs::File>;

/// The file under a writer, flushed, to be synced.
trait IntoFile {
    fn into_file(self) -> Result<std::fs::File, i32>;
}

impl IntoFile for Out {
    fn into_file(self) -> Result<std::fs::File, i32> {
        self.into_inner().map_err(|e| io_hr(e.error()))
    }
}

fn os_path(path: &WPath) -> String {
    let wide = path.to_extended();
    String::from_utf16_lossy(&wide[..wide.len().saturating_sub(1)])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::build_index;
    use crate::archive::index::tests::{TempDir, w, wpath};
    use std::sync::atomic::{AtomicBool, AtomicU64};

    #[test]
    fn a_typed_extension_names_its_format() {
        assert_eq!(format_of_name(r"D:\b\x.ZIP"), Some(PackFormat::Zip));
        assert_eq!(format_of_name("x.tar.gz"), Some(PackFormat::TarGz));
        assert_eq!(format_of_name("x.tar"), Some(PackFormat::Tar));
        assert_eq!(format_of_name("x.tgz"), Some(PackFormat::TarGz));
        assert_eq!(format_of_name("x.7z"), Some(PackFormat::SevenZ));
        assert_eq!(format_of_name("x.rar"), None);
        assert_eq!(format_of_name("x"), None);
    }

    #[test]
    fn a_new_format_changes_the_extension() {
        let f = |p, f| with_extension(p, f);
        assert_eq!(f(r"D:\b\Photos.zip", PackFormat::SevenZ), r"D:\b\Photos.7z");
        assert_eq!(f(r"D:\b\x.tar.gz", PackFormat::Zip), r"D:\b\x.zip");
        assert_eq!(f(r"D:\b\x.tgz", PackFormat::TarXz), r"D:\b\x.tar.xz");
        assert_eq!(
            f(r"D:\b\report.pdf", PackFormat::Zip),
            r"D:\b\report.pdf.zip"
        );
        assert_eq!(f(r"D:\b.d\x", PackFormat::Tar), r"D:\b.d\x.tar");
        assert_eq!(f("x.zip", PackFormat::TarBz2), "x.tar.bz2");
        assert_eq!(f(r"D:\b\.zip", PackFormat::Zip), r"D:\b\.zip.zip");
    }

    /// Two files (one in a folder), an empty folder and an empty file.
    fn items(t: &TempDir) -> Vec<PackItem> {
        let a = t.file("src\\a.txt");
        let b = t.file("src\\d\\b.txt");
        let e = t.file("src\\empty.txt");
        std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        std::fs::write(&a, "alpha ".repeat(300)).unwrap();
        std::fs::write(&b, "beta").unwrap();
        std::fs::write(&e, "").unwrap();
        let file = |p: &std::path::Path, inner: &str| PackItem {
            source: Some(wpath(p)),
            inner: inner.into(),
            size: std::fs::metadata(p).unwrap().len(),
            mtime: 133_000_000_000_000_000,
            attrs: 0x20,
        };
        let dir = |inner: &str| PackItem {
            source: None,
            inner: inner.into(),
            size: 0,
            mtime: 133_000_000_000_000_000,
            attrs: 0x10,
        };
        vec![
            file(&a, "a.txt"),
            dir("d"),
            file(&b, "d\\b.txt"),
            dir("empty dir"),
            file(&e, "empty.txt"),
        ]
    }

    fn pack(t: &TempDir, opts: &PackOptions) -> std::path::PathBuf {
        let p = t.file(&format!("out.{}", opts.format.name()));
        write_stream(
            &wpath(&p),
            &items(t),
            opts,
            &Control::default(),
            &Counters::default(),
        )
        .unwrap();
        p
    }

    fn read_back(p: &std::path::Path, pw: Option<&str>, inner: &str) -> String {
        let pw = pw.map(Password::new);
        let ix = build_index(&wpath(p), pw.as_ref(), &AtomicBool::new(false)).unwrap();
        let dst = p.with_extension(format!("{}.out", inner.replace('\\', "_")));
        crate::archive::extract::extract_entry_with(
            &wpath(p),
            &ix,
            &w(inner),
            &wpath(&dst),
            &Control::default(),
            &Counters::default(),
            &Default::default(),
            pw.as_ref(),
        )
        .unwrap();
        std::fs::read_to_string(&dst).unwrap()
    }

    #[test]
    fn each_stream_format_reads_back_with_the_apps_readers() {
        for format in PackFormat::ALL
            .into_iter()
            .filter(|f| *f != PackFormat::Zip)
        {
            for level in Level::ALL {
                let t = TempDir::new(&format!("pack-{}-{}", format.name(), level.name()));
                let opts = PackOptions {
                    format,
                    level,
                    password: None,
                };
                let p = pack(&t, &opts);
                let ix = build_index(&wpath(&p), None, &AtomicBool::new(false)).unwrap();
                let want = format.archive_format();
                // A tar at Store is a plain tar.
                if format == PackFormat::Tar || level != Level::Store {
                    assert_eq!(ix.format, want, "{format:?} {level:?}");
                }
                for (inner, is_dir) in [("d", true), ("empty dir", true), ("empty.txt", false)] {
                    let e = ix
                        .get(&w(inner))
                        .unwrap_or_else(|| panic!("{inner} {format:?}"));
                    assert_eq!(e.entry.is_dir(), is_dir, "{inner} {format:?}");
                }
                assert_eq!(
                    ix.get(&w("a.txt")).unwrap().entry.mtime / 10_000_000,
                    133_000_000_000_000_000 / 10_000_000,
                    "{format:?}"
                );
                assert_eq!(
                    read_back(&p, None, "d\\b.txt"),
                    "beta",
                    "{format:?} {level:?}"
                );
                assert!(read_back(&p, None, "a.txt").starts_with("alpha alpha"));
            }
        }
    }

    #[test]
    fn a_7z_with_a_password_hides_its_names_and_data() {
        let t = TempDir::new("pack-7z-pw");
        let opts = PackOptions {
            format: PackFormat::SevenZ,
            level: Level::Normal,
            password: Some(Password::new("secret")),
        };
        let p = pack(&t, &opts);
        assert_eq!(
            build_index(&wpath(&p), None, &AtomicBool::new(false)).err(),
            Some(crate::archive::E_PASSWORD_REQUIRED)
        );
        assert_eq!(read_back(&p, Some("secret"), "d\\b.txt"), "beta");
    }

    #[test]
    fn cancel_and_a_missing_source_leave_no_file() {
        let t = TempDir::new("pack-fail");
        let mut list = items(&t);
        let p = t.file("out.7z");
        let ctl = Control::default();
        ctl.cancel.store(true, Ordering::Relaxed);
        let opts = PackOptions {
            format: PackFormat::SevenZ,
            ..Default::default()
        };
        let r = write_stream(&wpath(&p), &list, &opts, &ctl, &Counters::default());
        assert_eq!(r.err().map(|e| e.1), Some(E_ABORTED));
        assert!(!p.exists());
        let gone = t.file("src\\gone.txt");
        list.push(PackItem {
            source: Some(wpath(&gone)),
            inner: "gone.txt".into(),
            size: 5,
            mtime: 0,
            attrs: 0,
        });
        for format in [PackFormat::SevenZ, PackFormat::TarGz] {
            let p = t.file(&format!("out2.{}", format.name()));
            let opts = PackOptions {
                format,
                ..Default::default()
            };
            let r = write_stream(
                &wpath(&p),
                &list,
                &opts,
                &Control::default(),
                &Counters::default(),
            );
            let (on, hr) = r.unwrap_err();
            assert_eq!(on, Some(wpath(&gone)), "{format:?}");
            assert_eq!(hr, 0x8007_0002_u32 as i32, "{format:?}: file not found");
            assert!(!p.exists(), "{format:?}");
        }
    }

    #[test]
    fn solid_blocks_are_cut_at_the_cap() {
        assert_eq!(solid_groups(&[], 10), Vec::<std::ops::Range<usize>>::new());
        assert_eq!(solid_groups(&[3, 3, 3], 10), vec![0..3]);
        assert_eq!(solid_groups(&[6, 6, 6], 10), vec![0..1, 1..2, 2..3]);
        assert_eq!(solid_groups(&[4, 5, 1, 20, 2], 10), vec![0..3, 3..4, 4..5]);
    }

    #[test]
    fn a_7z_error_that_is_not_one_of_the_disk_is_no_damage() {
        let other = sevenz_rust2::Error::Other("x".into());
        assert_eq!(writer_error(other, &|_| 0), crate::archive::E_PACK_FAILED);
        let io = sevenz_rust2::Error::Io(std::io::Error::from_raw_os_error(112), "".into());
        assert_eq!(writer_error(io, &|e| e.raw_os_error().unwrap()), 112);
    }

    #[test]
    fn files_are_counted_as_they_are_packed() {
        for format in [PackFormat::SevenZ, PackFormat::Tar, PackFormat::TarGz] {
            let t = TempDir::new(&format!("pack-files-{}", format.name()));
            let list = items(&t);
            let files = list.iter().filter(|i| i.source.is_some()).count() as u64;
            let done = AtomicU64::new(0);
            let p = t.file(&format!("f.{}", format.name()));
            let opts = PackOptions {
                format,
                ..Default::default()
            };
            write_stream_counting(
                &wpath(&p),
                &list,
                &opts,
                &Control::default(),
                &Counters::default(),
                &done,
            )
            .unwrap();
            assert_eq!(done.load(Ordering::Relaxed), files, "{format:?}");
        }
    }

    #[test]
    fn counters_count_what_was_read() {
        let t = TempDir::new("pack-count");
        let list = items(&t);
        let c = Counters::default();
        let p = t.file("c.tar");
        let opts = PackOptions {
            format: PackFormat::Tar,
            ..Default::default()
        };
        write_stream(&wpath(&p), &list, &opts, &Control::default(), &c).unwrap();
        let total: u64 = list.iter().map(|i| i.size).sum();
        assert_eq!(c.bytes_done.load(Ordering::Relaxed), total);
    }

    #[test]
    fn a_new_archive_is_written_beside_its_target() {
        let t = wpath(std::path::Path::new(r"C:\x\Photos.7z"));
        let tmp = temp_path(&t).to_string();
        assert!(tmp.starts_with(r"C:\x\Photos.7z.rc-pack-") && tmp.ends_with(".tmp"));
    }
}
