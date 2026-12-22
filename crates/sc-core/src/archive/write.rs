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

    /// A zip, a 7z and a tar holding `t.txt` and the folder `d` with `f.txt`.
    fn samples(t: &TempDir) -> [std::path::PathBuf; 3] {
        let [zip, seven, tar] = ["n.zip", "n.7z", "n.tar"].map(|n| t.file(n));
        make_zip(&zip);
        make_7z(&seven);
        std::fs::write(&tar, [0; 1024]).unwrap();
        let mut b = tar::Builder::new(std::fs::File::create(&tar).unwrap());
        let mut h = tar::Header::new_gnu();
        h.set_size(1);
        b.append_data(&mut h, "z", &b"z"[..]).unwrap();
        b.finish().unwrap();
        drop(b);
        let source = t.file("source");
        std::fs::write(&source, "text").unwrap();
        let add = |inner: &str| Change::AddFile {
            inner: inner.into(),
            source: wpath(&source),
            mtime: 133_000_000_000_000_000,
            attrs: 0x20,
        };
        let all = [zip, seven, tar];
        for p in &all {
            run(p, &[dir("dd"), add("t.txt"), add("dd\\f.txt")]).unwrap();
        }
        all
    }

    fn dir(inner: &str) -> Change {
        Change::AddDir {
            inner: inner.into(),
        }
    }

    fn content(p: &std::path::Path, inner: &str) -> String {
        let ix = build_index(&wpath(p), None, &AtomicBool::new(false)).unwrap();
        let out = p.with_extension("out");
        let _ = std::fs::remove_file(&out);
        crate::archive::extract::extract_entry_with(
            &wpath(p),
            &ix,
            &inner.encode_utf16().collect::<Vec<u16>>(),
            &wpath(&out),
            &Control::default(),
            &Counters::default(),
            &Default::default(),
            None,
        )
        .unwrap();
        std::fs::read_to_string(&out).unwrap()
    }

    fn run(p: &std::path::Path, changes: &[Change]) -> Result<(), i32> {
        let (ctl, counters) = (Control::default(), Counters::default());
        rewrite(
            &wpath(p),
            changes,
            &NewEntries::default(),
            None,
            &ctl,
            &counters,
        )
        .map(drop)
    }

    #[test]
    fn no_change_takes_the_name_of_another_entry() {
        let t = TempDir::new("w-taken");
        let two = |from: &str, to: &str| (from.to_string(), to.to_string());
        let rename = |from, to| {
            let (from, to) = two(from, to);
            Change::Rename { from, to }
        };
        let tree = |from, to| {
            let (from, to) = two(from, to);
            Change::RenameTree { from, to }
        };
        let copy = |from, to| {
            let (from, to) = two(from, to);
            Change::Copy { from, to }
        };
        for p in samples(&t) {
            let before = std::fs::read(&p).unwrap();
            for c in [
                dir("t.txt"),
                dir("DD\\F.TXT"),
                rename("t.txt", "dd\\f.txt"),
                rename("t.txt", "DD\\F.txt"),
                rename("t.txt", "dd"),
                copy("t.txt", "dd\\f.txt"),
                tree("dd", "t.txt"),
            ] {
                let got = run(&p, std::slice::from_ref(&c));
                assert_eq!(got, Err(super::super::E_NAME_TAKEN), "{p:?} {c:?}");
                assert!(std::fs::read(&p).unwrap() == before, "{p:?} {c:?}");
            }
            // The name is free once its entry goes, and a new case is no clash.
            let gone = Change::Delete {
                inner: "t.txt".into(),
            };
            run(&p, &[gone, dir("t.txt")]).unwrap();
            run(&p, &[rename("dd\\f.txt", "dd\\F.TXT")]).unwrap();
        }
    }

    #[test]
    fn many_renames_at_once() {
        let t = TempDir::new("w-many");
        for p in samples(&t) {
            let add = ["a", "b", "c", "e"].map(|n| {
                let source = t.file(n);
                std::fs::write(&source, n).unwrap();
                Change::AddFile {
                    inner: format!("dd\\{n}"),
                    source: wpath(&source),
                    mtime: 133_000_000_000_000_000,
                    attrs: 0x20,
                }
            });
            run(&p, &add).unwrap();
            let file = |from: &str, to: &str| Change::Rename {
                from: format!("dd\\{from}"),
                to: format!("dd\\{to}"),
            };
            // `a` and `b` change places, `c` takes the name of `e`, which goes on to `g`.
            let inner = [
                file("a", "b"),
                file("b", "a"),
                file("c", "e"),
                file("e", "g"),
                file("f.txt", "F.TXT"),
            ];
            run(&p, &inner).unwrap();
            // A folder and a file change names as well.
            let outer = [
                Change::RenameTree {
                    from: "dd".into(),
                    to: "t.txt".into(),
                },
                Change::Rename {
                    from: "t.txt".into(),
                    to: "dd".into(),
                },
            ];
            run(&p, &outer).unwrap();
            let ix = build_index(&wpath(&p), None, &AtomicBool::new(false)).unwrap();
            let at = |name: &str| ix.get(&name.encode_utf16().collect::<Vec<u16>>());
            for (name, want) in [
                ("dd", "text"),
                ("t.txt\\a", "b"),
                ("t.txt\\b", "a"),
                ("t.txt\\e", "c"),
                ("t.txt\\g", "e"),
                ("t.txt\\F.TXT", "text"),
            ] {
                assert!(at(name).is_some(), "{p:?} {name}");
                assert_eq!(content(&p, name), want, "{p:?} {name}");
            }
            assert!(at("t.txt\\c").is_none(), "{p:?}");
        }
    }

    #[test]
    fn a_folder_that_is_there_stays_as_it_is() {
        let t = TempDir::new("w-there");
        for p in samples(&t) {
            let list = || {
                let ix = build_index(&wpath(&p), None, &AtomicBool::new(false)).unwrap();
                let w: Vec<u16> = "dd".encode_utf16().collect();
                let f: Vec<u16> = "dd\\f.txt".encode_utf16().collect();
                assert!(ix.get(&f).is_some());
                ix.get(&w).unwrap().entry.mtime
            };
            let before = list();
            std::thread::sleep(std::time::Duration::from_millis(2100));
            run(&p, &[dir("DD")]).unwrap();
            assert_eq!(list(), before, "{p:?}");
        }
    }
}
