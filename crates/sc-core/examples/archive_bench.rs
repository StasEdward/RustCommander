//! Archive listing benchmark: time to build the index (what entering an archive waits for)
//! of a 10,000-entry zip and of a ~1 GiB tar.gz; then the time to add one small file to a
//! 10,000-entry zip and to a 1 GiB zip (a rewrite that raw-copies every other entry).
//!
//! Usage: cargo run --release -p sc-core --example archive_bench [zipwrite|tgz|rewrite]
//! (Each of these runs only that part; `rewrite`, changing a 7z and compressed tars and
//! cancelling that, only when named.)
//! The archives are written to %TEMP%\sc-bench-archive and removed at the end.

use sc_core::archive::build_index;
use sc_core::path::WPath;
use std::io::Write;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

const RUNS: usize = 3;

fn main() {
    let dir = std::env::temp_dir().join("sc-bench-archive");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create dir");
    if std::env::args().nth(1).as_deref() == Some("zipwrite") {
        zip_write_bench(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }

    if std::env::args().nth(1).as_deref() == Some("rewrite") {
        rewrite_bench(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }

    if std::env::args().nth(1).as_deref() == Some("tgz") {
        tgz_bench(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }

    let zip_path = dir.join("10k.zip");
    let t = Instant::now();
    make_zip(&zip_path, 10_000);
    println!(
        "wrote {} ({} bytes) in {:?}",
        zip_path.display(),
        size(&zip_path),
        t.elapsed()
    );
    report("10,000-entry zip", &zip_path);

    tgz_bench(&dir);

    let rar_path = dir.join("10k.rar");
    let t = Instant::now();
    make_rar(&rar_path, 10_000);
    println!(
        "wrote {} ({} bytes) in {:?}",
        rar_path.display(),
        size(&rar_path),
        t.elapsed()
    );
    report("10,000-entry RAR5", &rar_path);

    let big = dir.join("big.rar");
    let t = Instant::now();
    make_big_rar(&big, 128 << 20);
    println!(
        "wrote {} ({} bytes, 128 MiB uncompressed) in {:?}",
        big.display(),
        size(&big),
        t.elapsed()
    );
    extract_report("RAR5 128 MiB member, compressed", &big);

    zip_write_bench(&dir);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Listing a tar.gz, which reads it to its end.
fn tgz_bench(dir: &std::path::Path) {
    let tgz_path = dir.join("1g.tar.gz");
    let t = Instant::now();
    make_tgz(&tgz_path, 1024, 1 << 20);
    println!(
        "wrote {} ({} bytes, 1 GiB uncompressed) in {:?}",
        tgz_path.display(),
        size(&tgz_path),
        t.elapsed()
    );
    report("1 GiB tar.gz (1,024 x 1 MiB)", &tgz_path);
}

/// Adding one small file to a 10,000-entry zip and to a 1 GiB zip, median of 3.
fn zip_write_bench(dir: &std::path::Path) {
    let small = dir.join("added.txt");
    std::fs::write(&small, b"one small file\n").expect("write small file");
    let zw = dir.join("w10k.zip");
    make_zip(&zw, 10_000);
    add_report("add 1 file to a 10,000-entry zip", &zw, &small);
    let big = dir.join("w1g.zip");
    let t = Instant::now();
    make_big_zip(&big, 8, 128 << 20);
    println!(
        "wrote {} ({} bytes, 1 GiB uncompressed) in {:?}",
        big.display(),
        size(&big),
        t.elapsed()
    );
    add_report("add 1 file to a 1 GiB zip (8 x 128 MiB)", &big, &small);
}

/// Adding one small file to a 7z and to compressed tars, and how soon a Cancel in the middle of
/// the rewrite is obeyed (from the call to the return, with the new file removed).
fn rewrite_bench(dir: &std::path::Path) {
    use sc_core::archive::change::Change;
    use sc_core::archive::pack::{Level, PackItem, PackOptions, format_of_name, write_stream};
    use sc_core::archive::write::rewrite;
    use sc_core::copy::file::{Control, Counters};
    let wpath = |p: &std::path::Path| WPath::parse(&p.to_string_lossy()).expect("path");
    let small = dir.join("added.txt");
    std::fs::write(&small, b"one small file\n").expect("write small file");
    // 100 MB of text-like data: one solid 7z block, and four and a bit blocks of a tar.xz.
    let each = 25 << 20;
    let items: Vec<PackItem> = (0..4u32)
        .map(|i| {
            let p = dir.join(format!("blob_{i}.bin"));
            let data = words(each, 0x1234_5678 + i);
            std::fs::write(&p, data).expect("write blob");
            PackItem {
                source: Some(wpath(&p)),
                inner: format!("blob_{i}.bin"),
                size: each as u64,
                mtime: 0,
                attrs: 0x20,
            }
        })
        .collect();
    let add = [Change::AddFile {
        inner: "added.txt".into(),
        source: wpath(&small),
        mtime: 0,
        attrs: 0,
    }];
    let delete = [Change::Delete {
        inner: "blob_0.bin".into(),
    }];
    for (name, change, what) in [
        ("a.7z", &delete, "delete 1 of 4 files of a block"),
        ("a.tar.gz", &add, "add 1 file"),
        ("a.tar.xz", &add, "add 1 file"),
    ] {
        let p = wpath(&dir.join(name));
        let options = PackOptions {
            format: format_of_name(name).expect("format"),
            level: Level::Fast,
            password: None,
        };
        let (ctl, counters) = (Control::default(), Counters::default());
        let t = Instant::now();
        write_stream(&p, &items, &options, &ctl, &counters).expect("pack");
        let len = size(&dir.join(name));
        println!("{name}: packed 100 MB in {:?}", t.elapsed());
        let run = |ctl: &Control| {
            let new = Default::default();
            rewrite(&p, change, &new, None, ctl, &Counters::default())
        };
        let (file, spare) = (dir.join(name), dir.join("spare"));
        std::fs::copy(&file, &spare).expect("copy");
        let t = Instant::now();
        run(&Control::default()).expect("rewrite");
        let whole = t.elapsed();
        std::fs::copy(&spare, &file).expect("copy back");
        // In the middle, and near the end, when all data is with the compressor.
        let waits = [50, 90].map(|percent| {
            let ctl = Control::default();
            let (waited, result) = std::thread::scope(|s| {
                let job = s.spawn(|| run(&ctl));
                std::thread::sleep(whole * percent / 100);
                let t = Instant::now();
                ctl.cancel();
                let r = job.join().expect("no panic");
                (t.elapsed(), r)
            });
            assert!(result.is_err(), "ended before the cancel at {percent}%");
            assert_eq!(size(&file), len, "the archive is as it was");
            waited
        });
        println!(
            "{name}, 100 MB of words, {len} bytes: {what} {whole:?}; cancel at 50% and 90% returned in {waits:?}"
        );
        assert!(!dir.read_dir().expect("dir").any(|e| {
            let n = e.expect("entry").file_name();
            n.to_string_lossy().contains("rc-tmp")
        }));
    }
}

/// Text of words from a list of 8,192, short numbers of the list more often: it packs about
/// as source text does.
fn words(len: usize, seed: u32) -> Vec<u8> {
    let mut x = seed;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x
    };
    let list: Vec<Vec<u8>> = (0..8192)
        .map(|_| {
            (0..3 + next() % 8)
                .map(|_| b'a' + (next() % 26) as u8)
                .collect()
        })
        .collect();
    let mut data = Vec::with_capacity(len + 16);
    while data.len() < len {
        let n = next();
        data.extend_from_slice(&list[(n >> 8) as usize % (1 << (4 + n % 10))]);
        data.push(if n & 0xF0 == 0 { b'\n' } else { b' ' });
    }
    data.truncate(len);
    data
}

fn add_report(what: &str, archive: &std::path::Path, file: &std::path::Path) {
    use sc_core::archive::{change::Change, zip_write::rewrite};
    use sc_core::copy::file::{Control, Counters};
    let path = WPath::parse(&archive.to_string_lossy()).expect("path");
    let source = WPath::parse(&file.to_string_lossy()).expect("path");
    let len = size(archive);
    let mut times: Vec<Duration> = (0..RUNS)
        .map(|_| {
            let change = Change::AddFile {
                inner: "added.txt".into(),
                source: source.clone(),
                mtime: 0,
                attrs: 0,
            };
            let t = Instant::now();
            rewrite(&path, &[change], &Control::default(), &Counters::default()).expect("rewrite");
            t.elapsed()
        })
        .collect();
    let cancel = AtomicBool::new(false);
    let index = build_index(&path, None, &cancel).expect("index after rewrite");
    assert!(
        index
            .get(&"added.txt".encode_utf16().collect::<Vec<_>>())
            .is_some()
    );
    let all = times.clone();
    times.sort();
    let mid = times[RUNS / 2];
    let mbs = len as f64 / (1 << 20) as f64 / mid.as_secs_f64();
    println!("{what}: median {mid:?} ({mbs:.0} MiB/s of archive) (runs {all:?})");
}

/// `files` deflated (fast) files of `each` bytes of text-like data.
fn make_big_zip(p: &std::path::Path, files: usize, each: usize) {
    let mut z = zip::ZipWriter::new(std::io::BufWriter::new(
        std::fs::File::create(p).expect("create zip"),
    ));
    let o = zip::write::SimpleFileOptions::default()
        .compression_level(Some(1))
        .large_file(true);
    let mut data = vec![0u8; each];
    let mut x: u32 = 0x1234_5678;
    for i in 0..files {
        for byte in data.iter_mut() {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *byte = b"abcdefghij klmnop\n"[(x % 18) as usize];
        }
        z.start_file(format!("blob_{i}.bin"), o)
            .expect("start file");
        z.write_all(&data).expect("write");
    }
    z.finish().expect("finish zip");
}

/// `n` small files in 100 folders, RAR 5, stored.
fn make_rar(p: &std::path::Path, n: usize) {
    let mut b = rars::Builder::new(rars::ArchiveVersion::Rar50).store(true);
    for i in 0..n {
        b.add_bytes(
            format!("dir_{:03}/file_{i:05}.txt", i % 100).into_bytes(),
            format!("content of file {i}\n").into_bytes(),
            None,
            None,
        )
        .expect("add");
    }
    b.write_to_path(p, None).expect("write rar");
}

/// One file of `len` text-like bytes, RAR 5, compressed (fastest level).
fn make_big_rar(p: &std::path::Path, len: usize) {
    let mut data = vec![0u8; len];
    let mut x: u32 = 0x1234_5678;
    for byte in data.iter_mut() {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *byte = b"abcdefghij klmnop\n"[(x % 18) as usize];
    }
    let mut b = rars::Builder::new(rars::ArchiveVersion::Rar50).compression_level(Some(1));
    b.add_bytes(b"big.bin".to_vec(), data, None, None)
        .expect("add");
    b.write_to_path(p, None).expect("write rar");
}

/// Extraction time of the single member of `p`, median of 3.
fn extract_report(what: &str, p: &std::path::Path) {
    use sc_core::copy::file::{Control, Counters};
    let path = WPath::parse(&p.to_string_lossy()).expect("path");
    let index = build_index(&path, None, &AtomicBool::new(false)).expect("index");
    let out = p.with_extension("out");
    let mut times: Vec<Duration> = (0..RUNS)
        .map(|_| {
            let _ = std::fs::remove_file(&out);
            let dst = WPath::parse(&out.to_string_lossy()).expect("dst");
            let t = Instant::now();
            sc_core::archive::extract::extract_entry(
                &path,
                &index,
                &"big.bin".encode_utf16().collect::<Vec<u16>>(),
                &dst,
                &Control::default(),
                &Counters::default(),
            )
            .expect("extract");
            t.elapsed()
        })
        .collect();
    let all = times.clone();
    times.sort();
    let mid = times[RUNS / 2];
    let mbs = 128.0 / mid.as_secs_f64();
    println!("{what}: median {mid:?} ({mbs:.0} MiB/s) (runs {all:?})");
}

fn size(p: &std::path::Path) -> u64 {
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

fn report(what: &str, p: &std::path::Path) {
    let path = WPath::parse(&p.to_string_lossy()).expect("path");
    let cancel = AtomicBool::new(false);
    let mut times: Vec<Duration> = (0..RUNS)
        .map(|_| {
            let t = Instant::now();
            let index = build_index(&path, None, &cancel).expect("index");
            let e = t.elapsed();
            assert!(index.list(&[]).is_some_and(|root| !root.is_empty()));
            e
        })
        .collect();
    let all = times.clone();
    times.sort();
    println!("{what}: median {:?} (runs {all:?})", times[RUNS / 2]);
}

/// `n` small files spread over 100 folders, deflated.
fn make_zip(p: &std::path::Path, n: usize) {
    let mut z = zip::ZipWriter::new(std::io::BufWriter::new(
        std::fs::File::create(p).expect("create zip"),
    ));
    let o = zip::write::SimpleFileOptions::default();
    for i in 0..n {
        z.start_file(format!("dir_{:03}/file_{i:05}.txt", i % 100), o)
            .expect("start file");
        z.write_all(format!("content of file {i}\n").as_bytes())
            .expect("write");
    }
    z.finish().expect("finish zip");
}

/// `files` files of `each` bytes of text-like data, gzip level 1.
fn make_tgz(p: &std::path::Path, files: usize, each: usize) {
    let out = std::io::BufWriter::new(std::fs::File::create(p).expect("create tgz"));
    let gz = flate2::write::GzEncoder::new(out, flate2::Compression::fast());
    let mut b = tar::Builder::new(gz);
    let mut data = vec![0u8; each];
    let mut x: u32 = 0x1234_5678;
    for i in 0..files {
        // Cheap PRNG over a small alphabet: compresses like text, not like zeros.
        for byte in data.iter_mut() {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *byte = b"abcdefghij klmnop\n"[(x % 18) as usize];
        }
        let mut h = tar::Header::new_ustar();
        h.set_size(each as u64);
        h.set_mode(0o644);
        h.set_mtime(1_700_000_000);
        h.set_cksum();
        b.append_data(
            &mut h,
            format!("part_{:02}/blob_{i:04}.bin", i % 16),
            &data[..],
        )
        .expect("append");
    }
    b.into_inner()
        .expect("tar finish")
        .finish()
        .expect("gz finish")
        .flush()
        .expect("flush");
}
