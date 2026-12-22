//! The files of SSH servers in the panels.
//!
//! A folder of a server is shown like another, by a `WPath` of its own form (see
//! `sc_core::remote`). What differs is done here, on worker threads over the server's
//! connection: listing, opening a file (through a temporary copy), deleting, new folders,
//! renaming. Copying is a copy job with a connection in it.

use super::*;
use crate::connections::Connections;
use sc_core::remote::{self, Server, place, server_key, split_place};
use sc_core::sftp::{DirEntry, Error as SftpError, Sftp};
use std::result::Result;
use std::sync::Mutex;

/// Posted by the threads here: `MainWindow::server_rx` has something.
pub(super) const WM_APP_SERVER: u32 = WM_APP + 41;

const NOT_ON_A_SERVER: &str = "This is not available for files on a server";

/// Reasons of failures, by the generation or token they belong to: the messages for
/// listings and openings have room for a number only.
pub(super) type Reasons = Arc<Mutex<HashMap<u64, String>>>;

/// What a thread here has done.
pub(super) enum Done {
    /// The files of a server are to be shown: where they begin, or why not.
    Connected {
        panel: usize,
        server: String,
        home: Result<WPath, String>,
    },
    /// An operation on the files of `base`, shown in `panel`, has ended.
    Operation {
        panel: usize,
        base: WPath,
        focus: Option<Vec<u16>>,
        unmark: bool,
        result: Result<(), String>,
    },
}

/// An operation on a server's files.
enum Operation {
    /// Files, links, and folders with all they hold.
    Delete(Vec<Vec<u8>>),
    MakeDir(Vec<u8>),
    Rename(Vec<u8>, Vec<u8>),
}

/// State of the main window for servers.
pub(super) struct Servers {
    pub connections: Arc<Connections>,
    pub reasons: Reasons,
    tx: Sender<Done>,
    rx: Receiver<Done>,
    /// The tabs of the last run are being restored: no server is called.
    pub restoring: Cell<bool>,
}

impl Servers {
    pub(super) fn new() -> Self {
        let (tx, rx) = channel();
        Self {
            connections: Arc::default(),
            reasons: Reasons::default(),
            tx,
            rx,
            restoring: Cell::new(false),
        }
    }
}

fn set_reason(reasons: &Reasons, id: u64, why: String) {
    let mut r = reasons
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    r.insert(id, why);
}

/// Removes everything at `path`, links themselves and not what they lead to.
fn delete_all(sftp: &Sftp, path: &[u8]) -> Result<(), SftpError> {
    if !sftp.lstat(path)?.is_dir() {
        return sftp.remove_file(path);
    }
    let mut entries = Vec::new();
    sftp.read_dir(path, &mut |e| {
        entries.extend(e);
        true
    })?;
    for e in entries {
        let mut below = path.to_vec();
        below.push(b'/');
        below.extend_from_slice(&e.name);
        if e.attrs.is_dir() {
            delete_all(sftp, &below)?;
        } else {
            sftp.remove_file(&below)?;
        }
    }
    sftp.remove_dir(path)
}

impl Operation {
    fn run(&self, sftp: &Sftp) -> Result<(), SftpError> {
        match self {
            Operation::Delete(paths) => paths.iter().try_for_each(|p| delete_all(sftp, p)),
            Operation::MakeDir(p) => sftp.make_dir(p),
            Operation::Rename(from, to) => match sftp.lstat(to) {
                // Servers differ in what they say about a name that is taken.
                Ok(_) if from != to => Err(SftpError::Status {
                    code: 4,
                    text: "that name is taken".into(),
                }),
                _ => sftp.rename(from, to),
            },
        }
    }
}

/// The entries of a server's folder, as the panel lists them.
fn list(sftp: &Sftp, path: &[u8]) -> Result<Vec<Entry>, SftpError> {
    let mut found: Vec<DirEntry> = Vec::new();
    sftp.read_dir(path, &mut |e| {
        found.extend(e);
        true
    })?;
    // A link is what it leads to.
    let links: Vec<usize> = (0..found.len())
        .filter(|i| found[*i].attrs.is_link())
        .collect();
    let paths: Vec<Vec<u8>> = links
        .iter()
        .map(|i| {
            let mut p = path.to_vec();
            p.push(b'/');
            p.extend_from_slice(&found[*i].name);
            p
        })
        .collect();
    let mut targets = vec![None; found.len()];
    for (i, t) in links.into_iter().zip(sftp.stat_all(&paths)) {
        targets[i] = t;
    }
    Ok(found
        .iter()
        .zip(targets)
        .map(|(e, t)| remote::entry(e, t))
        .collect())
}

impl MainWindow {
    /// The server a place is on, among those the user has.
    pub(super) fn server_of(&self, place: &WPath) -> Option<Server> {
        let (key, _) = split_place(place)?;
        // A device is found again by its key; whether it is connected is for the connection.
        if key.starts_with("adb-") {
            return Some(super::console::device_server(&key));
        }
        self.servers()
            .into_iter()
            .find(|s| server_key(s.label()) == key)
    }

    /// The place panel `idx` shows, if it is on a server.
    pub(super) fn remote_place(&self, idx: usize) -> Option<WPath> {
        let st = self.panels[idx].st();
        st.model.path().filter(|p| p.is_remote()).cloned()
    }

    /// Panel `idx` shows a server: says that it cannot do that.
    pub(super) fn refuse_on_server(&self, idx: usize) -> bool {
        let there = self.remote_place(idx).is_some();
        if there {
            self.set_error(idx, NOT_ON_A_SERVER.into());
        }
        there
    }

    /// The reason kept for `id`, if any.
    pub(super) fn take_reason(&self, id: u64) -> Option<String> {
        let reasons = self.remote.reasons.lock();
        reasons
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&id)
    }

    /// Shows the files of `server` in a new tab of panel `idx`, once it is connected.
    pub(super) fn open_server(&self, idx: usize, server: Server) {
        self.open_server_at(idx, server, None);
    }

    /// Like `open_server`, in the folder `start` of the server instead of its home.
    pub(super) fn open_server_at(&self, idx: usize, server: Server, start: Option<&[u8]>) {
        let start = start.map(<[u8]>::to_vec);
        let label = server.label().to_string();
        self.set_error(idx, format!("Connecting to {label}..."));
        self.activate(idx);
        let connections = self.remote.connections.clone();
        let tx = self.remote.tx.clone();
        let hwnd_raw = self.hwnd().0 as isize;
        let _ = std::thread::Builder::new()
            .name("sc-connect".into())
            .spawn(move || {
                let key = server_key(server.label());
                let home = connections.get(&server).and_then(|sftp| {
                    let home = match &start {
                        Some(at) => at.clone(),
                        None => sftp.real_path(b".").map_err(|e| e.to_string())?,
                    };
                    Ok(place(&key, &home))
                });
                let _ = tx.send(Done::Connected {
                    panel: idx,
                    server: label,
                    home,
                });
                post(hwnd_raw, WM_APP_SERVER, 0, 0);
            });
    }

    /// WM_APP_SERVER.
    pub(super) fn on_server(&self) {
        while let Ok(done) = self.remote.rx.try_recv() {
            match done {
                Done::Connected {
                    panel,
                    server,
                    home,
                } => match home {
                    Ok(home) => {
                        self.panels[panel].st_mut().error = None;
                        self.new_tab_at(panel, home);
                    }
                    Err(why) => self.set_error(panel, format!("{server}: {why}")),
                },
                Done::Operation {
                    panel,
                    base,
                    focus,
                    unmark,
                    result,
                } => {
                    if unmark && result.is_ok() {
                        let mut st = self.panels[panel].st_mut();
                        if st.model.path() == Some(&base) {
                            st.model.unmark_all();
                        }
                    }
                    self.refresh_focus(panel, focus);
                    self.refresh(1 - panel);
                    match result {
                        Ok(()) => self.panels[panel].st_mut().error = None,
                        Err(why) => self.set_error(panel, why),
                    }
                    self.invalidate_chrome(panel);
                }
            }
        }
    }

    /// Lists a folder of a server on a worker thread, like another: the result comes back as
    /// list events. Connects first if need be.
    pub(super) fn spawn_server_listing(&self, req: ListRequest) {
        const E_REMOTE: i32 = sc_core::copy::E_REMOTE;
        let ListRequest {
            tag,
            generation,
            path,
            current,
        } = req;
        let server = self.server_of(&path);
        let connections = self.remote.connections.clone();
        let reasons = self.remote.reasons.clone();
        let tx = self.tx.clone();
        let hwnd_raw = self.hwnd().0 as isize;
        let work = move || {
            let listed = (|| {
                let server = server.ok_or("this server is not in the list any more")?;
                let (_, at) = split_place(&path).ok_or("no such place")?;
                let sftp = connections.get(&server)?;
                list(&sftp, &at).map_err(|e| e.to_string())
            })();
            if current.load(Ordering::Acquire) != generation {
                return;
            }
            let events = match listed {
                Ok(entries) => vec![
                    ListEvent::Batch {
                        tag,
                        generation,
                        entries,
                    },
                    ListEvent::Done { tag, generation },
                ],
                Err(why) => {
                    set_reason(&reasons, generation, why);
                    vec![ListEvent::Failed {
                        tag,
                        generation,
                        hresult: E_REMOTE,
                    }]
                }
            };
            for ev in events {
                if tx.send(ev).is_ok() {
                    post(hwnd_raw, WM_APP_LISTING, 0, 0);
                }
            }
        };
        let spawned = std::thread::Builder::new()
            .name("sc-server-list".into())
            .spawn(work);
        if let Err(e) = spawned {
            self.set_error(tag, format!("Cannot list the folder: {e}"));
        }
    }

    /// Runs `op` on the files that panel `idx` shows.
    fn run_on_server(
        &self,
        idx: usize,
        op: Operation,
        focus: Option<Vec<u16>>,
        unmark: bool,
        what: &str,
    ) {
        let Some(base) = self.remote_place(idx) else {
            return;
        };
        let Some(server) = self.server_of(&base) else {
            self.set_error(idx, "This server is not in the list any more".into());
            return;
        };
        self.set_error(idx, format!("{what}..."));
        let what = what.to_string();
        let connections = self.remote.connections.clone();
        let tx = self.remote.tx.clone();
        let hwnd_raw = self.hwnd().0 as isize;
        let spawned = std::thread::Builder::new()
            .name("sc-server-op".into())
            .spawn(move || {
                let result = connections
                    .get(&server)
                    .and_then(|sftp| op.run(&sftp).map_err(|e| e.to_string()))
                    .map_err(|e| format!("{what}: {e}"));
                let _ = tx.send(Done::Operation {
                    panel: idx,
                    base,
                    focus,
                    unmark,
                    result,
                });
                post(hwnd_raw, WM_APP_SERVER, 0, 0);
            });
        if let Err(e) = spawned {
            self.set_error(idx, e.to_string());
        }
    }

    /// F8 on a server: always asks, as there is no Recycle Bin there.
    pub(super) fn delete_on_server(&self, idx: usize) {
        let Some((base, names)) = self.selection(idx) else {
            return;
        };
        let Some((key, _)) = split_place(&base) else {
            return;
        };
        let text = wide(&format!(
            "Delete {} from {key}? A server has no Recycle Bin: it cannot be restored.",
            Self::describe(&names)
        ));
        // SAFETY: valid owner and NUL-terminated strings; no borrow is held.
        let answer = unsafe {
            crate::util::message_box(
                Some(self.hwnd()),
                PCWSTR(text.as_ptr()),
                w!("Delete"),
                MB_OKCANCEL | MB_ICONWARNING | MB_DEFBUTTON2,
            )
        };
        if answer != IDOK {
            return;
        }
        let paths = names
            .iter()
            .filter_map(|n| split_place(&base.join(n)).map(|(_, p)| p))
            .collect();
        self.run_on_server(idx, Operation::Delete(paths), None, true, "Delete");
    }

    /// F7 on a server.
    pub(super) fn new_folder_on_server(&self, idx: usize) {
        let Some(base) = self.remote_place(idx) else {
            return;
        };
        let Some(name) = self.ask("New folder", "Folder name:", "", None) else {
            return;
        };
        let Some(wide_name) = self.server_name(idx, &name) else {
            return;
        };
        if let Some((_, path)) = split_place(&base.join(&wide_name)) {
            let op = Operation::MakeDir(path);
            self.run_on_server(idx, op, Some(wide_name), false, "New folder");
        }
    }

    /// Shift+F6 on a server: `old`, in the folder `base`, is to be called `new`.
    pub(super) fn rename_on_server(&self, idx: usize, base: &WPath, old: &[u16], new: &str) {
        let Some(wide_name) = self.server_name(idx, new) else {
            return;
        };
        if let (Some((_, from)), Some((_, to))) = (
            split_place(&base.join(old)),
            split_place(&base.join(&wide_name)),
        ) {
            let op = Operation::Rename(from, to);
            self.run_on_server(idx, op, Some(wide_name), false, "Rename");
        }
    }

    /// `name`, typed by the user, as a name on a server; None, with a message, when it cannot
    /// be one.
    fn server_name(&self, idx: usize, name: &str) -> Option<Vec<u16>> {
        let name = name.trim();
        if name.is_empty() || name == "." || name == ".." || name.contains('/') {
            self.set_error(idx, "That cannot be a name on a server".into());
            return None;
        }
        Some(remote::name_to_wide(name.as_bytes()))
    }

    /// Enter, F3 and F4 on a file of a server: a temporary copy is fetched, then opened.
    pub(super) fn open_from_server(&self, idx: usize, kind: OpenKind) {
        let Some((file, is_dir, name)) = self.cursor_entry(idx) else {
            return;
        };
        if is_dir {
            if kind == OpenKind::View {
                self.set_error(idx, NOT_ON_A_SERVER.into());
            }
            return;
        }
        let (Some((_, path)), Some(server)) = (split_place(&file), self.server_of(&file)) else {
            return;
        };
        self.cancel_opening(idx);
        let shown = String::from_utf16_lossy(&name);
        self.set_error(idx, format!("Fetching {shown}... (Esc cancels)"));
        let token = self.next_generation();
        let ctl = Arc::new(sc_core::copy::file::Control::default());
        self.opening.borrow_mut()[idx] = Some(Opening {
            token,
            generation: self.panels[idx].st().generation,
            ctl: ctl.clone(),
        });
        let connections = self.remote.connections.clone();
        let reasons = self.remote.reasons.clone();
        let tx = self.extract_tx.clone();
        let hwnd_raw = self.hwnd().0 as isize;
        let spawned = std::thread::Builder::new()
            .name("sc-server-open".into())
            .spawn(move || {
                let fetched = connections
                    .get(&server)
                    .and_then(|sftp| fetch(&sftp, &path, &shown, &ctl).map_err(|e| e.to_string()));
                let result = fetched.map_err(|why| {
                    if ctl.is_cancelled() {
                        return sc_core::copy::file::E_ABORTED;
                    }
                    set_reason(&reasons, token, why);
                    sc_core::copy::E_REMOTE
                });
                let _ = tx.send(Extracted {
                    panel: idx,
                    token,
                    kind,
                    result,
                    name,
                    inner: file.as_wide().to_vec(),
                });
                post(hwnd_raw, WM_APP_EXTRACTED, 0, 0);
            });
        if let Err(e) = spawned {
            self.cancel_opening(idx);
            self.set_error(idx, e.to_string());
        }
    }

    /// F4 on a server's file `file`, fetched as `temp`: it is offered to be put back when
    /// the editor has changed it.
    pub(super) fn edit_from_server(
        &self,
        idx: usize,
        editor: &str,
        temp: &WPath,
        dir: Option<WPath>,
        file: &[u16],
    ) -> bool {
        let Some(file) = WPath::parse_wide(file).filter(WPath::is_remote) else {
            return false;
        };
        let copy = std::path::PathBuf::from(temp.to_string());
        let Some(stamp) = edit_session::stamp(&copy) else {
            return false;
        };
        let id = self.next_edit.get();
        self.next_edit.set(id + 1);
        // Never trimmed (it is not kept for reuse), but said for the same rule everywhere.
        archive_temp::TempArea::global().protect(&copy);
        self.edit_sessions.borrow_mut().push(Session {
            id,
            panel: idx,
            inner: file.as_wide().to_vec(),
            archive: file,
            temp: copy,
            file_stamp: stamp,
            archive_stamp: stamp,
            encrypted: false,
            state: EditState::Editing,
        });
        let hwnd_raw = self.hwnd().0 as isize;
        edit_session::launch(editor.to_string(), temp, dir, move |exit| {
            post(hwnd_raw, WM_APP_EDIT_DONE, id as usize, exit as isize);
        });
        true
    }

    /// Puts the edited copy `temp` back to its place `file` on the server. The job's id.
    pub(super) fn save_to_server(&self, idx: usize, temp: &WPath, file: &WPath) -> Option<u64> {
        let (key, _) = split_place(file)?;
        let Some(sftp) = self.remote.connections.existing(&key) else {
            self.set_error(idx, format!("{key}: not connected. Show its files first"));
            return None;
        };
        let spec = JobSpec {
            kind: Kind::Copy,
            sources: vec![temp.clone()],
            source_archive: None,
            password: None,
            target_archive: None,
            pack: None,
            archive_edit: None,
            remote: Some(sftp),
            target: Target::As(file.clone()),
            mask: MaskSet::parse_names(copy_dialog::DEFAULT_MASK),
            mode: OverwriteMode::OverwriteAll,
        };
        let base = temp.parent()?.0;
        self.start_copy_job(idx, base, spec, false)
    }

    /// The connection a copy between `sources` and `target` needs: Ok(None) when both are on
    /// disk.
    pub(super) fn copy_connection(
        &self,
        sources: &[WPath],
        target: &WPath,
    ) -> Result<Option<Sftp>, String> {
        let mut keys: Vec<String> = sources
            .iter()
            .chain([target])
            .filter_map(|p| split_place(p).map(|(key, _)| key))
            .collect();
        keys.dedup();
        match keys.as_slice() {
            [] => Ok(None),
            [key] => match self.remote.connections.existing(key) {
                Some(sftp) => Ok(Some(sftp)),
                None => Err(format!(
                    "{key}: not connected. Show its files in a panel first"
                )),
            },
            _ => Err("Copying straight between two servers is not supported".into()),
        }
    }
}

/// Fetches the file `path` of the server as `name` into a temporary folder of its own.
fn fetch(
    sftp: &Sftp,
    path: &[u8],
    name: &str,
    ctl: &sc_core::copy::file::Control,
) -> std::io::Result<WPath> {
    use std::io::{Error, Read, Write};
    let dir = archive_temp::TempArea::global().fresh_dir()?;
    let file = dir.join(sc_core::archive::names::sanitize_component(name));
    let mut from = sftp.reader(path)?;
    let mut to = std::fs::File::create_new(&file)?;
    let mut buf = vec![0u8; 128 << 10];
    loop {
        if ctl.is_cancelled() {
            drop(to);
            let _ = std::fs::remove_dir_all(&dir);
            return Err(Error::other("cancelled"));
        }
        match from.read(&mut buf)? {
            0 => break,
            n => to.write_all(&buf[..n])?,
        }
    }
    WPath::parse(&file.to_string_lossy()).ok_or_else(|| Error::other("no temporary folder"))
}
