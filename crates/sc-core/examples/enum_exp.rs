//! Experiment: FindFirstFileExW (FindExInfoBasic + LARGE_FETCH, what `listing::enumerate`
//! uses) against GetFileInformationByHandleEx(FileIdExtdDirectoryInfo) with chosen
//! buffer sizes (the documented wrapper of NtQueryDirectoryFile).
//!
//! Usage: cargo run --release -p sc-core --example enum_exp -- [BIG_DIR] [WALK_ROOT]
//! BIG_DIR defaults to %TEMP%\sc-bench-100k (create it with list_bench --create),
//! WALK_ROOT to C:\Windows. Prints medians of interleaved runs.

#[cfg(windows)]
fn main() {
    use sc_core::path::WPath;
    use std::time::{Duration, Instant};

    let args: Vec<String> = std::env::args().skip(1).collect();
    let big = args.first().cloned().unwrap_or_else(|| {
        std::env::temp_dir()
            .join("sc-bench-100k")
            .to_string_lossy()
            .into_owned()
    });
    let walk_root = args.get(1).cloned().unwrap_or_else(|| r"C:\Windows".into());
    let big = WPath::parse(&big).expect("BIG_DIR must be a full path");
    let walk_root = WPath::parse(&walk_root).expect("WALK_ROOT must be a full path");

    type Enum = fn(&WPath, &mut dyn FnMut(&[u16], u32) -> bool) -> Result<(), i32>;
    let methods: [(&str, Enum); 6] = [
        ("FindFirstFileExW", find),
        ("enumerate (new)", |p, f| {
            sc_core::listing::enumerate(p, &mut |e| f(&e.name, e.attrs))
        }),
        ("GFIBHE 64K", |p, f| gfi(p, 64 << 10, 64 << 10, f)),
        ("GFIBHE 4K->64K", |p, f| gfi(p, 4 << 10, 64 << 10, f)),
        ("GFIBHE 256K", |p, f| gfi(p, 256 << 10, 256 << 10, f)),
        ("GFIBHE 4K->256K", |p, f| gfi(p, 4 << 10, 256 << 10, f)),
    ];
    let median = |mut v: Vec<Duration>| {
        v.sort();
        v[v.len() / 2]
    };

    println!("Big folder: {}", big);
    let mut first = vec![Vec::new(); methods.len()];
    let mut full = vec![Vec::new(); methods.len()];
    let mut counts = vec![0usize; methods.len()];
    for _ in 0..15 {
        for (i, (_, m)) in methods.iter().enumerate() {
            let t = Instant::now();
            let mut n = 0usize;
            let mut t_first = None;
            m(&big, &mut |_, _| {
                n += 1;
                if n == 256 {
                    t_first = Some(t.elapsed());
                }
                true
            })
            .expect("enumerate");
            full[i].push(t.elapsed());
            first[i].push(t_first.unwrap_or_default());
            counts[i] = n;
        }
    }
    for (i, (name, _)) in methods.iter().enumerate() {
        println!(
            "  {name:18} entries {:6}  first 256: {:6.2} ms  full: {:6.2} ms",
            counts[i],
            median(first[i].clone()).as_secs_f64() * 1e3,
            median(full[i].clone()).as_secs_f64() * 1e3
        );
    }

    println!("Single-threaded walk: {}", walk_root);
    let mut walk = vec![Vec::new(); methods.len()];
    let mut walk_counts = vec![(0usize, 0usize); methods.len()];
    for _ in 0..3 {
        for (i, (_, m)) in methods.iter().enumerate() {
            let t = Instant::now();
            let mut stack = vec![walk_root.clone()];
            let (mut dirs, mut files) = (0usize, 0usize);
            while let Some(dir) = stack.pop() {
                let _ = m(&dir, &mut |name, attrs| {
                    if attrs & 0x10 != 0 {
                        dirs += 1;
                        if attrs & 0x400 == 0 {
                            stack.push(dir.join(name));
                        }
                    } else {
                        files += 1;
                    }
                    true
                });
            }
            walk[i].push(t.elapsed());
            walk_counts[i] = (dirs, files);
        }
    }
    for (i, (name, _)) in methods.iter().enumerate() {
        println!(
            "  {name:18} dirs {:7} files {:8}  time: {:7.1} ms",
            walk_counts[i].0,
            walk_counts[i].1,
            median(walk[i].clone()).as_secs_f64() * 1e3
        );
    }
}

#[cfg(windows)]
fn find(path: &sc_core::path::WPath, f: &mut dyn FnMut(&[u16], u32) -> bool) -> Result<(), i32> {
    sc_core::listing::enumerate_find(path, &mut |e| f(&e.name, e.attrs))
}

/// GetFileInformationByHandleEx(FileIdExtdDirectoryInfo): `first` bytes for the first
/// call, `next` bytes for the rest.
#[cfg(windows)]
fn gfi(
    path: &sc_core::path::WPath,
    first: usize,
    next: usize,
    f: &mut dyn FnMut(&[u16], u32) -> bool,
) -> Result<(), i32> {
    use windows::Win32::Foundation::{CloseHandle, ERROR_NO_MORE_FILES, GENERIC_ACCESS_RIGHTS};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdExtdDirectoryInfo, FileIdExtdDirectoryRestartInfo,
        GetFileInformationByHandleEx, OPEN_EXISTING,
    };
    use windows::core::PCWSTR;

    let wide = path.to_shell_display_nul();
    // SAFETY: NUL-terminated path; handle closed below.
    let h = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_ACCESS_RIGHTS(FILE_LIST_DIRECTORY.0).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .map_err(|e| e.code().0)?;
    let mut buf = vec![0u64; next.max(first) / 8];
    let mut class = FileIdExtdDirectoryRestartInfo;
    let mut size = first;
    let mut result = Ok(());
    'outer: loop {
        // SAFETY: buf is at least `size` bytes and 8-byte aligned.
        let r =
            unsafe { GetFileInformationByHandleEx(h, class, buf.as_mut_ptr().cast(), size as u32) };
        if let Err(e) = r {
            if e.code() != ERROR_NO_MORE_FILES.to_hresult() {
                result = Err(e.code().0);
            }
            break;
        }
        class = FileIdExtdDirectoryInfo;
        size = next;
        let bytes: &[u8] =
            // SAFETY: reinterpreting the u64 buffer as bytes.
            unsafe { std::slice::from_raw_parts(buf.as_ptr().cast(), buf.len() * 8) };
        let mut off = 0usize;
        loop {
            let rd = |o: usize| u32::from_le_bytes(bytes[off + o..off + o + 4].try_into().unwrap());
            let next_off = rd(0) as usize;
            let attrs = rd(56);
            let name_len = rd(60) as usize / 2;
            let name: Vec<u16> = bytes[off + 88..off + 88 + name_len * 2]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            let is_dot = name == [b'.' as u16] || name == [b'.' as u16, b'.' as u16];
            if !is_dot && !f(&name, attrs) {
                break 'outer;
            }
            if next_off == 0 {
                break;
            }
            off += next_off;
        }
    }
    // SAFETY: handle from CreateFileW, closed once.
    unsafe {
        let _ = CloseHandle(h);
    }
    result
}

#[cfg(not(windows))]
fn main() {}
