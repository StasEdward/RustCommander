//! Experiment: which part limits parallel scaling, the walker or the enumerator?
//! `walk_exp <root> <threads> <mode>`; mode: ours | std | nolarge

#[cfg(windows)]
fn main() {
    use sc_core::entry::Entry;
    use sc_core::path::WPath;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Instant;

    let a: Vec<String> = std::env::args().collect();
    let root = WPath::parse(&a[1]).unwrap();
    let threads: usize = a[2].parse().unwrap();
    let fifo = a[3].ends_with("-fifo");
    let mode = a[3].trim_end_matches("-fifo").to_string();

    struct Q {
        stack: Mutex<(std::collections::VecDeque<WPath>, usize)>,
        cv: Condvar,
    }
    let q = Arc::new(Q {
        stack: Mutex::new((std::collections::VecDeque::from([root]), 0)),
        cv: Condvar::new(),
    });
    let files = Arc::new(AtomicU64::new(0));
    let dirs = Arc::new(AtomicUsize::new(0));
    let t = Instant::now();
    let hs: Vec<_> = (0..threads)
        .map(|_| {
            let (q, files, dirs, mode) = (q.clone(), files.clone(), dirs.clone(), mode.clone());
            std::thread::spawn(move || {
                let local_mode = mode == "local";
                let mut local: Vec<WPath> = Vec::new();
                loop {
                    let dir = if let Some(d) = local.pop() {
                        Some(d)
                    } else {
                        let mut g = q.stack.lock().unwrap();
                        loop {
                            let d = if fifo {
                                g.0.pop_front()
                            } else {
                                g.0.pop_back()
                            };
                            if let Some(d) = d {
                                g.1 += 1;
                                break Some(d);
                            }
                            if g.1 == 0 {
                                q.cv.notify_all();
                                break None;
                            }
                            g = q.cv.wait(g).unwrap();
                        }
                    };
                    let Some(dir) = dir else { return };
                    dirs.fetch_add(1, Ordering::Relaxed);
                    let mut subs = Vec::new();
                    let mut n = 0u64;
                    match mode.as_str() {
                        "std" => {
                            let p = format!(r"\\?\{}", dir);
                            if let Ok(rd) = std::fs::read_dir(&p) {
                                for e in rd.flatten() {
                                    let ft = e.file_type();
                                    if ft.as_ref().is_ok_and(|f| f.is_dir()) {
                                        let name: Vec<u16> = e
                                            .file_name()
                                            .to_string_lossy()
                                            .encode_utf16()
                                            .collect();
                                        subs.push(dir.join(&name));
                                    } else {
                                        n += 1;
                                    }
                                }
                            }
                        }
                        _ => {
                            let _ = enumerate(&dir, mode == "nolarge", &mut |e: Entry| {
                                if e.is_dir() {
                                    if e.attrs & 0x400 == 0 {
                                        subs.push(dir.join(&e.name));
                                    }
                                } else {
                                    n += 1;
                                }
                                true
                            });
                        }
                    }
                    files.fetch_add(n, Ordering::Relaxed);
                    if local_mode {
                        local.extend(subs);
                        // Share the oldest (biggest) subtrees when others are hungry.
                        let mut g = q.stack.lock().unwrap();
                        if g.0.len() < threads && local.len() > 1 {
                            let give = local.len() / 2;
                            g.0.extend(local.drain(..give));
                            drop(g);
                            q.cv.notify_all();
                        } else if local.is_empty() {
                            g.1 -= 1;
                            drop(g);
                            q.cv.notify_all();
                        }
                        continue;
                    }
                    let mut g = q.stack.lock().unwrap();
                    g.0.extend(subs);
                    g.1 -= 1;
                    drop(g);
                    q.cv.notify_all();
                }
            })
        })
        .collect();
    for h in hs {
        h.join().unwrap();
    }
    println!(
        "{mode} x{threads}: {:.2} s, dirs {}, files {}",
        t.elapsed().as_secs_f64(),
        dirs.load(Ordering::Relaxed),
        files.load(Ordering::Relaxed)
    );

    fn enumerate(path: &WPath, nolarge: bool, f: &mut dyn FnMut(Entry) -> bool) -> Result<(), ()> {
        use windows::Win32::Storage::FileSystem::*;
        use windows::core::PCWSTR;
        let pattern = path.to_search_pattern();
        let mut data = WIN32_FIND_DATAW::default();
        let flags = if nolarge {
            FIND_FIRST_EX_FLAGS(0)
        } else {
            FIND_FIRST_EX_LARGE_FETCH
        };
        // SAFETY: valid pattern and out buffer.
        let h = unsafe {
            FindFirstFileExW(
                PCWSTR(pattern.as_ptr()),
                FindExInfoBasic,
                &mut data as *mut _ as *mut _,
                FindExSearchNameMatch,
                None,
                flags,
            )
        }
        .map_err(|_| ())?;
        loop {
            let len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(260);
            let name = &data.cFileName[..len];
            if name != [46] && name != [46, 46] {
                f(Entry::new(name, 0, 0, data.dwFileAttributes));
            }
            // SAFETY: valid handle.
            if unsafe { FindNextFileW(h, &mut data) }.is_err() {
                break;
            }
        }
        // SAFETY: valid handle.
        unsafe {
            let _ = FindClose(h);
        }
        Ok(())
    }
}

#[cfg(not(windows))]
fn main() {}
