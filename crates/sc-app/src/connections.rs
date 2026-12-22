//! The connections to SSH servers, for their files: one for each server, shared by all its
//! tabs and jobs. Windows' `ssh.exe` makes each, so keys, the agent and `~/.ssh/config` work
//! as in a console; what ssh asks, `askpass` asks the user.

use crate::askpass;
use crate::util::wide;
use sc_core::remote::{Server, server_key};
use sc_core::sftp::Sftp;
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{CREATE_NO_WINDOW, CreateEventW, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
use windows::core::PCWSTR;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A server's connection. Held locked while it is being made, so that two tabs opened at
/// once ask for one password.
type Slot = Arc<Mutex<Option<Sftp>>>;

#[derive(Default)]
pub struct Connections {
    slots: Mutex<HashMap<String, Slot>>,
}

impl Connections {
    fn slot(&self, key: &str) -> Slot {
        lock(&self.slots)
            .entry(key.to_string())
            .or_default()
            .clone()
    }

    /// The connection to `server`, made now if there is none. Blocks, until the user has
    /// answered what ssh asks: not for the UI thread.
    pub fn get(&self, server: &Server) -> Result<Sftp, String> {
        let slot = self.slot(&server_key(server.label()));
        let mut slot = lock(&slot);
        if let Some(sftp) = slot.as_ref().filter(|s| s.alive()) {
            return Ok(sftp.clone());
        }
        *slot = None; // the old ssh ends
        let sftp = if server.adb {
            Sftp::adb(&server.host).map_err(|e| e.to_string())?
        } else {
            connect(server)?
        };
        *slot = Some(sftp.clone());
        Ok(sftp)
    }

    /// The connection to the server with this key, if there is a living one. Does not block.
    pub fn existing(&self, key: &str) -> Option<Sftp> {
        let slot = self.slot(key);
        let slot = slot.try_lock().ok()?;
        slot.as_ref().filter(|s| s.seems_alive()).cloned()
    }
}

/// Ends ssh with the connection.
struct Ssh(Arc<Mutex<Child>>);

impl Drop for Ssh {
    fn drop(&mut self) {
        let mut child = lock(&self.0);
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// A named event of our own.
struct Event(HANDLE);

// SAFETY: a kernel handle is a number valid in the whole process; waiting on it is
// thread-safe.
unsafe impl Send for Event {}
// SAFETY: as above.
unsafe impl Sync for Event {}

impl Event {
    fn is_set(&self, wait: Duration) -> bool {
        // SAFETY: a live handle.
        unsafe { WaitForSingleObject(self.0, wait.as_millis() as u32).0 == 0 }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// The arguments of ssh for the files of `server`.
fn arguments(server: &Server) -> Vec<String> {
    // What is of no use to it, or (a command of its own for the host) in its way.
    let options = [
        "ConnectTimeout=20",
        "ServerAliveInterval=15",
        "ServerAliveCountMax=3",
        "ForwardAgent=no",
        "ForwardX11=no",
        "ClearAllForwardings=yes",
        "PermitLocalCommand=no",
        "RequestTTY=no",
        "RemoteCommand=none",
    ];
    let mut args: Vec<String> = Vec::new();
    for o in options {
        args.push("-o".into());
        args.push(o.into());
    }
    args.push("-s".into()); // what follows the host is a subsystem
    args.extend(server.ssh_args());
    args.push("sftp".into());
    args
}

fn connect(server: &Server) -> Result<Sftp, String> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let ssh = crate::programs::ssh()
        .ok_or("ssh.exe not found: add the OpenSSH Client in Windows' optional features")?;
    let name = format!(
        r"Local\RustCommander-askpass-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let name_w = wide(&name);
    // SAFETY: NUL-terminated name; the handle is owned below.
    let cancelled = unsafe { CreateEventW(None, true, false, PCWSTR(name_w.as_ptr())) }
        .map(|h| Arc::new(Event(h)))
        .map_err(|e| e.message().trim_end().to_string())?;
    let mut command = Command::new(ssh);
    command
        .args(arguments(server))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW.0);
    if let Ok(home) = std::env::var("USERPROFILE") {
        command.current_dir(home);
    }
    askpass::hand_to(&mut command, &name);
    // Its question may come in front of us.
    // SAFETY: no preconditions.
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("ssh cannot be started: {e}"))?;
    let (Some(out), Some(input), Some(errors)) =
        (child.stdout.take(), child.stdin.take(), child.stderr.take())
    else {
        return Err("ssh cannot be started".into());
    };
    // What it complains about, for the message.
    let said = Arc::new(Mutex::new(Vec::<String>::new()));
    let listener = {
        let said = said.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(errors).lines().map_while(Result::ok) {
                let mut said = lock(&said);
                said.push(line.trim().to_string());
                if said.len() > 20 {
                    said.remove(0);
                }
            }
        })
    };
    let child = Arc::new(Mutex::new(child));
    // The user's Cancel ends it: ssh would only ask again.
    let settled = Arc::new(AtomicBool::new(false));
    let was_cancelled = Arc::new(AtomicBool::new(false));
    {
        let (child, settled, was_cancelled) =
            (child.clone(), settled.clone(), was_cancelled.clone());
        std::thread::spawn(move || {
            while !settled.load(Ordering::Relaxed) {
                if cancelled.is_set(Duration::from_millis(200)) {
                    was_cancelled.store(true, Ordering::Relaxed);
                    let _ = lock(&child).kill();
                    return;
                }
            }
        });
    }
    let result = Sftp::connect(out, input, Ssh(child.clone()));
    settled.store(true, Ordering::Relaxed);
    result.map_err(|e| {
        let _ = lock(&child).kill();
        let _ = lock(&child).wait();
        // Its last words are in once it has ended.
        let start = std::time::Instant::now();
        while !listener.is_finished() && start.elapsed() < Duration::from_secs(1) {
            std::thread::sleep(Duration::from_millis(20));
        }
        if was_cancelled.load(Ordering::Relaxed) {
            return "cancelled".to_string();
        }
        explain(&lock(&said), &e.to_string())
    })
}

/// The reason a connection failed: what ssh said last, if it said anything of use.
fn explain(said: &[String], otherwise: &str) -> String {
    let lines: Vec<&str> = said
        .iter()
        .map(String::as_str)
        .filter(|l| {
            !l.is_empty()
                && !l.starts_with("Warning: Permanently added")
                && !l.starts_with("@@@")
                && !l.starts_with("debug")
        })
        .collect();
    match lines.as_slice() {
        [] => otherwise.to_string(),
        l => l[l.len().saturating_sub(2)..].join(" "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_name_the_subsystem_last() {
        let s = Server {
            host: "nas".into(),
            user: "me".into(),
            ..Server::default()
        };
        let args = arguments(&s);
        assert_eq!(args[args.len() - 3..], ["--", "nas", "sftp"]);
        assert!(args.contains(&"-s".to_string()));
        let dashes = args.iter().position(|a| a == "--").unwrap();
        assert!(args.iter().position(|a| a == "-s").unwrap() < dashes);
    }

    #[test]
    fn a_failure_is_explained_by_ssh() {
        let said = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(explain(&said(&[]), "x"), "x");
        assert_eq!(
            explain(
                &said(&[
                    "Warning: Permanently added 'nas' to the list of known hosts.",
                    "me@nas: Permission denied (publickey).",
                    ""
                ]),
                "x"
            ),
            "me@nas: Permission denied (publickey)."
        );
    }

    #[test]
    fn a_host_that_is_not_there_is_told() {
        let s = Server {
            host: "no-such-host.invalid".into(),
            ..Server::default()
        };
        let c = Connections::default();
        let e = c.get(&s).unwrap_err();
        assert!(
            e.to_lowercase().contains("host") || e.contains("ssh.exe"),
            "{e}"
        );
        assert!(c.existing("no-such-host.invalid").is_none());
    }
}
