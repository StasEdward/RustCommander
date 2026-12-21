//! Copy benchmark: the new engine (`sc_core::copy::start`) against IFileOperation.
//!
//! Usage: cargo run --release -p sc-shell --example copy_bench -- [SRC_ROOT] [DST_ROOT]
//! Both default to %TEMP%. Sets: a folder of 2,000 x 4 KiB files and one 2 GiB file.
//! Each set is copied 3 times per engine; targets are deleted between runs and
//! everything is removed at the end.

#[cfg(windows)]
fn main() {
    use sc_core::copy::{JobEvent, JobSpec, Kind, OverwriteMode, Target, start};
    use sc_core::mask::MaskSet;
    use sc_core::path::WPath;
    use sc_shell::fileop::{FileOp, OpOutcome, spawn};
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    const RUNS: usize = 3;
    const SMALL_FILES: usize = 2_000;
    const BIG_BYTES: u64 = 2 << 30;

    fn wide(p: &Path) -> Vec<u16> {
        p.to_string_lossy().encode_utf16().collect()
    }

    fn median(v: &mut [Duration]) -> Duration {
        v.sort();
        v[v.len() / 2]
    }

    fn new_engine(src: &Path, dst_dir: &Path) -> Duration {
        let (tx, rx) = channel();
        let spec = JobSpec {
            kind: Kind::Copy,
            sources: vec![WPath::parse(&src.to_string_lossy()).expect("source path")],
            source_archive: None,
            password: None,
            target_archive: None,
            pack: None,
            archive_edit: None,
            remote: None,
            target: Target::Into(WPath::parse(&dst_dir.to_string_lossy()).expect("dest path")),
            mask: MaskSet::parse("*.*"),
            mode: OverwriteMode::OverwriteAll,
        };
        let t = Instant::now();
        let _handle = start(spec, tx, Arc::new(|| {}));
        let (_, ev) = rx.recv().expect("engine channel closed before Finished");
        let JobEvent::Finished(s) = ev else {
            panic!("unexpected prompt from the engine");
        };
        let el = t.elapsed();
        assert!(s.failed.is_empty(), "engine failures: {:?}", s.failed);
        el
    }

    fn old_engine(src: &Path, dst_dir: &Path) -> Duration {
        let (tx, rx) = channel();
        let t = Instant::now();
        spawn(
            FileOp::Copy {
                sources: vec![wide(src)],
                dest: wide(dst_dir),
                new_name: None,
            },
            0,
            move |o| {
                let _ = tx.send((o, Instant::now()));
            },
        );
        let (outcome, end) = rx.recv().expect("fileop finished");
        assert_eq!(outcome, OpOutcome::Done, "IFileOperation outcome");
        end - t
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    let src_root: PathBuf = args
        .first()
        .map(Into::into)
        .unwrap_or_else(std::env::temp_dir);
    let dst_root: PathBuf = args
        .get(1)
        .map(Into::into)
        .unwrap_or_else(std::env::temp_dir);
    let src_base = src_root.join("sc-copybench-src");
    let dst_base = dst_root.join("sc-copybench-dst");
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(0);
    println!(
        "cpus {cpus}, src {}, dst {}",
        src_base.display(),
        dst_base.display()
    );

    let _ = std::fs::remove_dir_all(&src_base);
    let _ = std::fs::remove_dir_all(&dst_base);
    std::fs::create_dir_all(&src_base).expect("create src base");
    std::fs::create_dir_all(&dst_base).expect("create dst base");

    // Source sets, created once.
    let small = src_base.join("small");
    std::fs::create_dir_all(&small).expect("create small");
    let mut block = vec![0u8; 4096];
    for n in 0..SMALL_FILES {
        for (i, b) in block.iter_mut().enumerate() {
            *b = (n.wrapping_mul(31).wrapping_add(i)) as u8;
        }
        std::fs::write(small.join(format!("file_{n:04}.bin")), &block).expect("write small");
    }
    let big = src_base.join("big.bin");
    {
        let mut f = std::io::BufWriter::with_capacity(
            1 << 20,
            std::fs::File::create(&big).expect("create big"),
        );
        let mut chunk = vec![0u8; 1 << 20];
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..(BIG_BYTES >> 20) {
            for b in chunk.chunks_mut(8) {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                b.copy_from_slice(&x.to_le_bytes()[..b.len()]);
            }
            f.write_all(&chunk).expect("write big");
        }
        f.flush().expect("flush big");
    }
    println!("sources ready");

    let sets: [(&str, &Path); 2] = [("2,000 x 4 KiB folder", &small), ("2 GiB file", &big)];
    type Engine = fn(&Path, &Path) -> Duration;
    let engines: [(&str, Engine); 2] = [("new engine", new_engine), ("IFileOperation", old_engine)];
    let mut rows = Vec::new();
    for (set_name, src) in sets {
        // Each run goes in a fixed order: the new engine first, then IFileOperation. For the single big
        // file the target is flushed (FlushFileBuffers) and that time is added for both.
        let flush = src.is_file();
        let mut times: Vec<Vec<Duration>> = vec![Vec::new(); engines.len()];
        for run in 1..=RUNS {
            for (i, (eng_name, f)) in engines.iter().enumerate() {
                let out = dst_base.join("out");
                let _ = std::fs::remove_dir_all(&out);
                std::fs::create_dir_all(&out).expect("create out");
                let mut el = f(src, &out);
                let copied = out.join(src.file_name().unwrap());
                assert!(copied.exists(), "target missing: {}", copied.display());
                if flush {
                    let t = Instant::now();
                    std::fs::OpenOptions::new()
                        .write(true)
                        .open(&copied)
                        .and_then(|f| f.sync_all())
                        .expect("flush target");
                    el += t.elapsed();
                }
                println!("{set_name} | {eng_name} | run {run}: {el:?}");
                times[i].push(el);
                let _ = std::fs::remove_dir_all(&out);
            }
        }
        for (i, (eng_name, _)) in engines.iter().enumerate() {
            rows.push((set_name, *eng_name, median(&mut times[i])));
        }
    }
    println!("\n| set | engine | median of {RUNS} |\n|---|---|---|");
    for (s, e, m) in &rows {
        println!("| {s} | {e} | {:.0} ms |", m.as_secs_f64() * 1000.0);
    }

    let _ = std::fs::remove_dir_all(&dst_base);
    let _ = std::fs::remove_dir_all(&src_base);
    println!("deleted bench data");
}

#[cfg(not(windows))]
fn main() {}
