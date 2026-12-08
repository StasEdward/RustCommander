//! Search benchmark: `cargo run --release -p sc-core --example search_bench -- C:\ "*.dll" [threads]`
//! Prints time, hits and scanned counts, then measures cancel latency on the same root.

#[cfg(windows)]
fn main() {
    use sc_core::mask::MaskSet;
    use sc_core::path::WPath;
    use sc_core::search::{SearchEvent, SearchQuery, start};
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    let args: Vec<String> = std::env::args().collect();
    let root = WPath::parse(args.get(1).map_or(r"C:\", |s| s)).expect("root must be a full path");
    let mask = args.get(2).cloned().unwrap_or_else(|| "*.dll".into());
    let threads: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
    println!(
        "seek penalty (HDD) for {root}: {:?}",
        sc_core::storage::has_seek_penalty(&root)
    );
    let query = SearchQuery {
        roots: vec![root],
        masks: MaskSet::parse(&mask),
        threads,
        ..SearchQuery::default()
    };

    let run = |query: SearchQuery, cancel_after: Option<Duration>| {
        let (tx, rx) = channel();
        let t = Instant::now();
        let h = start(1, query, tx, || {});
        let mut first_hit = None;
        let mut cancelled_at = None;
        loop {
            if let (Some(after), None) = (cancel_after, cancelled_at)
                && t.elapsed() >= after
            {
                h.cancel();
                cancelled_at = Some(Instant::now());
            }
            match rx.recv_timeout(Duration::from_millis(5)) {
                Ok(SearchEvent::Batch { hits, .. }) => {
                    if first_hit.is_none() && !hits.is_empty() {
                        first_hit = Some(t.elapsed());
                    }
                }
                Ok(SearchEvent::Done {
                    stats,
                    cancelled,
                    elapsed,
                    ..
                }) => {
                    let cancel_latency = cancelled_at.map(|c| c.elapsed());
                    return (stats, cancelled, elapsed, first_hit, cancel_latency);
                }
                Err(_) => {}
            }
        }
    };

    let (stats, _, elapsed, first, _) = run(query.clone(), None);
    println!(
        "full: {:.2} s, first hit {:?}, hits {}, dirs {}, files {}, errors {}",
        elapsed.as_secs_f64(),
        first,
        stats.hits,
        stats.dirs,
        stats.files,
        stats.errors
    );
    for after in [200u64, 1000] {
        let (_, cancelled, _, _, latency) = run(query.clone(), Some(Duration::from_millis(after)));
        println!("cancel after {after} ms: cancelled={cancelled}, Done arrived after {latency:?}");
    }
}

#[cfg(not(windows))]
fn main() {}
