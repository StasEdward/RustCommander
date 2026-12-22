//! One entry point for changing an archive of any format that can be changed.

use super::change::{Change, Rewritten};
use super::zip_write::NewEntries;
use super::{E_NOT_ARCHIVE, E_READ_ONLY, Format, Password, index, sevenz_write, tar_write};
use crate::copy::file::{Control, Counters};
use crate::path::WPath;

/// Archives of this format can be changed: every one the app opens but RAR.
pub fn is_writable(format: Format) -> bool {
    format != Format::Rar
}

/// Rewrites `archive` with `changes`; its contents, not its name, decide the format. The
/// caller holds the archive's write gate and has settled conflicts. `new` says how a zip
/// stores what is added; `password` is for an encrypted 7z. A failure, a Cancel or a panic
/// of a decoder leaves the archive as it was and no file next to it.
pub fn rewrite(
    archive: &WPath,
    changes: &[Change],
    new: &NewEntries,
    password: Option<&Password>,
    ctl: &Control,
    counters: &Counters,
) -> Result<Rewritten, i32> {
    super::guarded(|| {
        super::file_stamp(archive)?; // a missing or locked file has its own error
        match index::format_of(archive).ok_or(E_NOT_ARCHIVE)? {
            Format::Rar => Err(E_READ_ONLY),
            Format::Zip => super::zip_write::rewrite_with(archive, changes, new, ctl, counters)
                .map(|()| Rewritten::default()),
            Format::SevenZ => sevenz_write::rewrite(archive, changes, password, ctl, counters),
            tar => tar_write::rewrite(archive, tar, changes, ctl, counters),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::index::build_index;
    use crate::archive::index::tests::{TempDir, make_7z, make_zip, wpath};
    use std::sync::atomic::AtomicBool;

    fn mkdir(p: &std::path::Path) -> Result<Rewritten, i32> {
        rewrite(
            &wpath(p),
            &[Change::AddDir {
                inner: "new".into(),
            }],
            &NewEntries::default(),
            None,
            &Control::default(),
            &Counters::default(),
        )
    }

    #[test]
    fn the_file_decides_the_format() {
        let t = TempDir::new("w-format");
        let seven = t.file("x.zip");
        make_7z(&seven);
        let zip = t.file("x.7z");
        make_zip(&zip);
        let tar = t.file("x.bin");
        let mut b = tar::Builder::new(std::fs::File::create(&tar).unwrap());
        let mut h = tar::Header::new_gnu();
        h.set_size(1);
        b.append_data(&mut h, "a", &b"a"[..]).unwrap();
        b.finish().unwrap();
        drop(b);
        for (p, format) in [
            (&seven, Format::SevenZ),
            (&zip, Format::Zip),
            (&tar, Format::Tar),
        ] {
            mkdir(p).unwrap();
            let ix = build_index(&wpath(p), None, &AtomicBool::new(false)).unwrap();
            assert_eq!(ix.format, format);
            let new: Vec<u16> = "new".encode_utf16().collect();
            assert!(ix.get(&new).is_some_and(|e| e.entry.is_dir()));
        }
    }

    #[test]
    fn rar_and_other_files_are_refused() {
        let t = TempDir::new("w-refuse");
        let rar = t.file("x.zip");
        let test = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/rar/stored.rar");
        std::fs::copy(test, &rar).unwrap();
        assert_eq!(mkdir(&rar).map(drop), Err(E_READ_ONLY));
        let text = t.file("x.7z");
        std::fs::write(&text, "text").unwrap();
        assert_eq!(mkdir(&text).map(drop), Err(E_NOT_ARCHIVE));
        assert!(!is_writable(Format::Rar) && is_writable(Format::TarXz));
    }
}
