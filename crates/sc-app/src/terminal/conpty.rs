//! A console program run without a window: Windows' pseudo console (ConPTY), with threads
//! that read what it shows, write what is typed, and wait for its end.
//!
//! The functions are looked up when they are needed: Windows 10 before 1809 has none, and an
//! exe that imports them would not start there.

use crate::util::wide;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows::Win32::System::Console::{COORD, HPCON};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject,
};
use windows::core::{HRESULT, PCSTR, PCWSTR, PWSTR, s, w};

/// Output waiting to be shown; the program is held up while there is more.
const MAX_WAITING: usize = 1 << 20;

/// What runs in the console.
#[derive(Debug, Clone)]
pub struct Spec {
    pub command_line: String,
    /// Folder it starts in (None: ours).
    pub dir: Option<String>,
    /// Environment variables it gets besides ours.
    pub env: Vec<(String, String)>,
}

type CreateFn = unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut HPCON) -> HRESULT;
type ResizeFn = unsafe extern "system" fn(HPCON, COORD) -> HRESULT;
type CloseFn = unsafe extern "system" fn(HPCON);

#[derive(Clone, Copy)]
struct Api {
    create: CreateFn,
    resize: ResizeFn,
    close: CloseFn,
}

/// The pseudo console functions, where Windows has them.
fn api() -> Option<Api> {
    // SAFETY: kernel32 is always loaded; the exports have these documented signatures.
    unsafe {
        let k = GetModuleHandleW(w!("kernel32.dll")).ok()?;
        let get = |name: PCSTR| GetProcAddress(k, name);
        Some(Api {
            create: std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateFn>(get(
                s!("CreatePseudoConsole"),
            )?),
            resize: std::mem::transmute::<unsafe extern "system" fn() -> isize, ResizeFn>(get(
                s!("ResizePseudoConsole"),
            )?),
            close: std::mem::transmute::<unsafe extern "system" fn() -> isize, CloseFn>(get(s!(
                "ClosePseudoConsole"
            ))?),
        })
    }
}

/// Whether this Windows can run a program in our console.
pub fn available() -> bool {
    api().is_some()
}

/// A handle closed when it goes. Handles may be used and closed from any thread.
struct Owned(HANDLE);

impl Owned {
    /// A method, so that a closure takes the whole handle along and not its number.
    fn get(&self) -> HANDLE {
        self.0
    }
}

// SAFETY: a kernel handle is a number valid in the whole process.
unsafe impl Send for Owned {}
// SAFETY: as above; the calls made with it are thread-safe.
unsafe impl Sync for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

#[derive(Default)]
struct Waiting {
    bytes: Vec<u8>,
    /// The program's exit code, once all its output is in `bytes` or taken.
    exit: Option<u32>,
    /// `wake` was called and the bytes have not been taken since.
    woken: bool,
    /// Nobody will take any more.
    closed: bool,
}

/// What the program wrote, between the thread reading it and the window showing it.
struct Output {
    state: Mutex<Waiting>,
    taken: Condvar,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl Output {
    fn lock(&self) -> MutexGuard<'_, Waiting> {
        // A panic elsewhere leaves plain bytes: still usable.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Changes the state, and wakes the window if it has not been since it last looked.
    fn change(&self, f: impl FnOnce(&mut Waiting)) {
        let wake = {
            let mut s = self.lock();
            f(&mut s);
            !s.closed && !std::mem::replace(&mut s.woken, true)
        };
        if wake {
            (self.wake)();
        }
    }

    /// Adds `bytes`, waiting while there is too much already.
    fn push(&self, bytes: &[u8]) {
        let mut s = self.lock();
        while s.bytes.len() > MAX_WAITING && !s.closed {
            s = self.taken.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        drop(s);
        self.change(|s| {
            if !s.closed {
                s.bytes.extend_from_slice(bytes);
            }
        });
    }
}

/// The pseudo console, closed by whoever takes it first.
struct Console(Mutex<Option<(Api, HPCON)>>);

// SAFETY: an HPCON may be used from any thread; the mutex keeps a resize and the close apart.
unsafe impl Send for Console {}
// SAFETY: as above.
unsafe impl Sync for Console {}

impl Console {
    fn take(&self) -> Option<(Api, HPCON)> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// Ends the console: the program in it is told to close. May block until its last
    /// output is read.
    fn close(&self) {
        if let Some((api, hpc)) = self.take() {
            // SAFETY: taken out of the mutex, so closed once.
            unsafe { (api.close)(hpc) };
        }
    }
}

/// A program running in a pseudo console. Dropping it ends the program.
pub struct Pty {
    console: Arc<Console>,
    process: Arc<Owned>,
    output: Arc<Output>,
    input: Sender<Vec<u8>>,
}

fn coord(cols: usize, rows: usize) -> COORD {
    let clamp = |v: usize| v.clamp(1, i16::MAX as usize) as i16;
    COORD {
        X: clamp(cols),
        Y: clamp(rows),
    }
}

/// The environment block of our own variables with `extra` in place of, or added to, them.
fn environment(extra: &[(String, String)]) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let mut block: Vec<u16> = Vec::new();
    for (k, v) in std::env::vars_os() {
        let ours = k.to_string_lossy();
        if extra.iter().any(|(e, _)| ours.eq_ignore_ascii_case(e)) {
            continue;
        }
        block.extend(k.encode_wide());
        block.push(u16::from(b'='));
        block.extend(v.encode_wide());
        block.push(0);
    }
    for (k, v) in extra {
        block.extend(format!("{k}={v}").encode_utf16());
        block.push(0);
    }
    block.push(0);
    block
}

impl Pty {
    /// Starts `spec` in a console of `cols` by `rows`. `wake` is called, on some thread, when
    /// there is something for [`Pty::take`].
    pub fn start(
        spec: &Spec,
        cols: usize,
        rows: usize,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Pty, String> {
        let api = api().ok_or("This version of Windows has no embedded console")?;
        let err =
            |what: &str, e: windows::core::Error| format!("{what}: {}", e.message().trim_end());
        let pipe = || -> Result<(Owned, Owned), String> {
            let (mut r, mut w) = (HANDLE::default(), HANDLE::default());
            // SAFETY: valid out pointers; the handles are owned below.
            unsafe { CreatePipe(&mut r, &mut w, None, 0) }.map_err(|e| err("Pipe", e))?;
            Ok((Owned(r), Owned(w)))
        };
        let (in_read, in_write) = pipe()?;
        let (out_read, out_write) = pipe()?;
        let mut hpc = HPCON::default();
        // SAFETY: live pipe ends, which the console duplicates; a valid out pointer.
        unsafe {
            (api.create)(
                coord(cols, rows),
                in_read.get(),
                out_write.get(),
                0,
                &mut hpc,
            )
        }
        .ok()
        .map_err(|e| err("Console", e))?;
        let console = Arc::new(Console(Mutex::new(Some((api, hpc)))));
        // The console has its own copies now; ours would keep the pipes open after its end.
        drop((in_read, out_write));
        let process = match create_process(spec, hpc) {
            Ok(p) => Arc::new(p),
            Err(e) => {
                // Nothing to show, and nobody reads: closed elsewhere, as it may block.
                let console = console.clone();
                std::thread::spawn(move || {
                    console.close();
                    drop(out_read);
                });
                return Err(err("Cannot start the program", e));
            }
        };
        let output = Arc::new(Output {
            state: Mutex::default(),
            taken: Condvar::new(),
            wake: Box::new(wake),
        });
        let (input, typed) = channel();
        let threads = spawn_threads(
            console.clone(),
            process.clone(),
            output.clone(),
            out_read,
            in_write,
            typed,
        );
        let pty = Pty {
            console,
            process,
            output,
            input,
        };
        // On a failure the drop of `pty` ends the program again.
        threads.map_err(|e| format!("Cannot start the program: {e}"))?;
        Ok(pty)
    }

    /// What the program wrote since the last call, and its exit code once it has ended and
    /// nothing more will come.
    pub fn take(&self) -> (Vec<u8>, Option<u32>) {
        let mut s = self.output.lock();
        s.woken = false;
        let out = (std::mem::take(&mut s.bytes), s.exit);
        drop(s);
        self.output.taken.notify_all();
        out
    }

    /// Types `bytes` into the program.
    pub fn write(&self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            let _ = self.input.send(bytes); // fails only once the program has ended
        }
    }

    pub fn resize(&self, cols: usize, rows: usize) {
        let console = self.console.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((api, hpc)) = *console {
            // SAFETY: a live console: it is taken out of the mutex before it is closed.
            unsafe {
                let _ = (api.resize)(hpc, coord(cols, rows));
            }
        }
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        self.output.lock().closed = true;
        self.output.taken.notify_all();
        let (console, process) = (self.console.clone(), self.process.clone());
        // Closing waits for the console's last output; not here, on the UI thread.
        let _ = std::thread::Builder::new()
            .name("sc-console-close".into())
            .spawn(move || {
                const GRACE_MS: u32 = 3000;
                console.close();
                // SAFETY: a live process handle.
                unsafe {
                    if WaitForSingleObject(process.get(), GRACE_MS).0 != 0 {
                        let _ = TerminateProcess(process.get(), 1);
                    }
                }
            });
    }
}

/// Starts the program of `spec` in the console `hpc`.
fn create_process(spec: &Spec, hpc: HPCON) -> windows::core::Result<Owned> {
    let mut line = wide(&spec.command_line);
    let dir = spec.dir.as_deref().map(wide);
    let env = environment(&spec.env);
    let mut size = 0usize;
    // SAFETY: the first call only asks for the size (and reports the missing buffer as an
    // error); the buffer of u64 is aligned and as large as asked for. All strings outlive
    // the calls. The thread handle is closed here, the process handle owned by the result.
    unsafe {
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
        let mut buf = vec![0u64; size.div_ceil(8).max(1)];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(buf.as_mut_ptr().cast());
        InitializeProcThreadAttributeList(Some(list), 1, None, &mut size)?;
        let result = (|| {
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                Some(hpc.0 as *const _),
                size_of::<HPCON>(),
                None,
                None,
            )?;
            let mut si = STARTUPINFOEXW {
                lpAttributeList: list,
                ..Default::default()
            };
            si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            // No standard handles: without this the program would get ours, if we have
            // any (started from a shell), instead of the console's.
            si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            let mut pi = PROCESS_INFORMATION::default();
            CreateProcessW(
                PCWSTR::null(),
                Some(PWSTR(line.as_mut_ptr())),
                None,
                None,
                false,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                Some(env.as_ptr().cast()),
                dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
                &si.StartupInfo,
                &mut pi,
            )?;
            let _ = CloseHandle(pi.hThread);
            Ok(Owned(pi.hProcess))
        })();
        DeleteProcThreadAttributeList(list);
        result
    }
}

fn spawn_threads(
    console: Arc<Console>,
    process: Arc<Owned>,
    output: Arc<Output>,
    out_read: Owned,
    in_write: Owned,
    typed: Receiver<Vec<u8>>,
) -> std::io::Result<()> {
    let named = |name: &str| std::thread::Builder::new().name(name.into());
    let out = output.clone();
    let reader = named("sc-console-read").spawn(move || {
        let mut buf = vec![0u8; 64 << 10];
        loop {
            let mut n = 0u32;
            // SAFETY: a live pipe end; the buffer is writable for its length.
            let ok = unsafe { ReadFile(out_read.get(), Some(&mut buf), Some(&mut n), None) };
            if ok.is_err() || n == 0 {
                return; // the console has closed its end
            }
            out.push(&buf[..n as usize]);
        }
    })?;
    named("sc-console-write").spawn(move || {
        while let Ok(bytes) = typed.recv() {
            let mut rest = &bytes[..];
            while !rest.is_empty() {
                let mut n = 0u32;
                // SAFETY: a live pipe end; the slice outlives the call.
                let ok = unsafe { WriteFile(in_write.get(), Some(rest), Some(&mut n), None) };
                if ok.is_err() || n == 0 {
                    return;
                }
                rest = &rest[n as usize..];
            }
        }
    })?;
    named("sc-console-wait").spawn(move || {
        let mut code = 0u32;
        // SAFETY: a live process handle and a valid out pointer.
        unsafe {
            WaitForSingleObject(process.get(), INFINITE);
            let _ = GetExitCodeProcess(process.get(), &mut code);
        }
        // The console shows what is left and closes its end; then all output is in.
        console.close();
        let _ = reader.join();
        output.change(|s| s.exit = Some(code));
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::{Duration, Instant};

    fn cmd(args: &str) -> Spec {
        let shell = crate::programs::comspec().unwrap();
        Spec {
            command_line: format!("\"{shell}\" {args}"),
            dir: None,
            env: vec![("SC_TEST_VALUE".into(), "from the app".into())],
        }
    }

    /// Runs `spec`, types `keys` when `after` has been shown, and returns what it wrote
    /// until its end.
    fn run(spec: &Spec, after: &str, keys: &str) -> (String, Option<u32>) {
        let (tx, rx) = channel();
        let pty = Pty::start(spec, 80, 25, move || {
            let _ = tx.send(());
        })
        .unwrap();
        let start = Instant::now();
        let mut text = String::new();
        let mut keys = Some(keys.to_string());
        while start.elapsed() < Duration::from_secs(20) {
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(()) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            let (bytes, exit) = pty.take();
            text.push_str(&String::from_utf8_lossy(&bytes));
            // The console asks where its cursor is, or what kind of terminal we are.
            if text.contains("\u{1b}[c") {
                pty.write(b"\x1b[?6c".to_vec());
            }
            if !after.is_empty()
                && text.contains(after)
                && let Some(k) = keys.take()
            {
                pty.write(k.into_bytes());
            }
            if exit.is_some() {
                return (text, exit);
            }
        }
        (text, None)
    }

    #[test]
    fn a_program_runs_and_ends() {
        let (text, exit) = run(&cmd("/d /c echo value=%SC_TEST_VALUE%& exit 7"), "", "");
        assert_eq!(exit, Some(7), "{text:?}");
        assert!(text.contains("value=from the app"), "{text:?}");
    }

    #[test]
    fn what_is_typed_reaches_the_program() {
        let (text, exit) = run(
            &cmd("/d /q /v /c set /p x=name? & echo got !x!"),
            "name?",
            "abc\r",
        );
        assert_eq!(exit, Some(0), "{text:?}");
        assert!(text.contains("got abc"), "{text:?}");
    }

    #[test]
    fn a_program_that_is_not_there_says_so() {
        let spec = Spec {
            command_line: r"C:\sc_no_such_program.exe".into(),
            dir: None,
            env: Vec::new(),
        };
        assert!(Pty::start(&spec, 80, 25, || {}).is_err());
    }

    #[test]
    fn dropping_it_ends_the_program() {
        let pty = Pty::start(&cmd("/d /k"), 80, 25, || {}).unwrap();
        let process = pty.process.clone();
        std::thread::sleep(Duration::from_millis(300));
        drop(pty);
        // SAFETY: a live process handle.
        let ended = unsafe { WaitForSingleObject(process.get(), 10_000) };
        assert_eq!(ended.0, 0);
    }

    #[test]
    fn extra_variables_replace_ours() {
        let block = environment(&[("pAtH".into(), "x".into())]);
        let text = String::from_utf16_lossy(&block);
        let path: Vec<&str> = text
            .split('\0')
            .filter(|v| v.to_ascii_lowercase().starts_with("path="))
            .collect();
        assert_eq!(path, ["pAtH=x"]);
        assert!(text.ends_with("\0\0"));
    }
}
