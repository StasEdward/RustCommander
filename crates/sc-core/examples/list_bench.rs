//! Listing benchmark for the M1 metric "100,000 files: time to first rows / full load".
//!
//! Usage: cargo run --release -p sc-core --example list_bench -- [DIR] [--create N] [--delete]
//! Without DIR it uses %TEMP%\sc-bench-100k. `--create N` fills the folder with N empty
//! files first (skipped if it already has that many). `--delete` removes it afterwards.

use sc_core::listing::{ListEvent, ListRequest, spawn_listing};
use sc_core::panel::PanelModel;
use sc_core::path::WPath;
use sc_core::sort::SortSpec;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::mpsc::channel;
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut dir = std::env::temp_dir().join("sc-bench-100k");
    let mut create = 0usize;
    let mut delete = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--create" => {
                create = args
                    .get(i + 1)
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(100_000);
                i += 1;
            }
            "--delete" => delete = true,
            other => dir = other.into(),
        }
        i += 1;
    }
    if create > 0 {
        std::fs::create_dir_all(&dir).expect("create dir");
        let existing = std::fs::read_dir(&dir).map(|r| r.count()).unwrap_or(0);
        if existing < create {
            let t = Instant::now();
            for n in existing..create {
                std::fs::write(dir.join(format!("file_{n:06}.txt")), b"").expect("create file");
            }
            println!("created {} files in {:?}", create - existing, t.elapsed());
        }
    }

    let path = WPath::parse(&dir.to_string_lossy()).expect("absolute path");
    for run in 1..=3 {
        let (tx, rx) = channel();
        let t0 = Instant::now();
        spawn_listing(
            ListRequest {
                tag: 0,
                generation: 1,
                path: path.clone(),
                current: Arc::new(AtomicU64::new(1)),
            },
            tx,
            || {},
        );
        // Mirror what the UI does: reset on the first batch, append + re-sort afterwards.
        let mut model = PanelModel::new(SortSpec::default());
        let mut first = None;
        let mut batches = 0;
        let mut sort_time = std::time::Duration::ZERO;
        for ev in rx {
            match ev {
                ListEvent::Batch { entries, .. } => {
                    batches += 1;
                    let s = Instant::now();
                    if first.is_none() {
                        model.reset(path.clone(), entries);
                        first = Some(t0.elapsed());
                    } else {
                        model.append(entries);
                    }
                    sort_time += s.elapsed();
                }
                ListEvent::Done { .. } => break,
                ListEvent::Failed { hresult, .. } => panic!("listing failed: {hresult:#x}"),
            }
        }
        println!(
            "run {run}: {} entries, first batch {:?}, full {:?}, {batches} batches, UI-side sort total {:?}",
            model.row_count(),
            first.unwrap_or_default(),
            t0.elapsed(),
            sort_time
        );
    }
    if delete {
        let _ = std::fs::remove_dir_all(&dir);
        println!("deleted {}", dir.display());
    }
}
