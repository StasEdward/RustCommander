//! Consoles in the panels' tabs, and the `ssh` button that opens them.
//!
//! A console tab is a tab like another, with a `Terminal` and no listing: its window covers
//! the file list and the status line of the panel while the tab is the active one. As its
//! model is empty, the commands for files find nothing to act on there; anything that would
//! show a folder goes to a tab with files first (`leave_console`).

use super::*;
use crate::server_dialog;
use crate::terminal::conpty::{self, Spec};
use crate::terminal::{Note, Terminal};
use sc_core::adb;
use sc_core::remote::{self, Server};
use std::os::windows::process::CommandExt;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

/// What the menu of the `ssh` button offers.
#[derive(Clone)]
enum Choice {
    Files(Server),
    Console(Server),
    PowerShell,
    Cmd,
    Servers,
}

/// What waits for the devices of the ADB server.
pub(super) enum AdbRequest {
    /// The menu of the `adb` button.
    Menu,
    /// A console in the folder `path` of the device `key`.
    Console { key: String, path: Vec<u8> },
}

/// The devices (or why there are none) for the request of panel `idx`.
pub(super) struct AdbAnswer {
    idx: usize,
    request: AdbRequest,
    devices: std::result::Result<Vec<adb::Device>, String>,
}

/// How long `adb start-server` may take.
const ADB_START_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The devices the ADB server knows. Starts the server (with adb.exe) if it does not run,
/// and gives up on that after `ADB_START_WAIT`. Blocks: not for the UI thread.
fn fetch_devices(exe: Option<String>) -> std::result::Result<Vec<adb::Device>, String> {
    if let Ok(found) = adb::devices() {
        return Ok(found);
    }
    let Some(exe) = exe else {
        return Err(
            "adb.exe not found: install the Android platform-tools, or give its path in Options"
                .into(),
        );
    };
    let mut command = std::process::Command::new(exe);
    command
        .arg("start-server")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0);
    let mut child = command
        .spawn()
        .map_err(|e| format!("adb.exe cannot be started: {e}"))?;
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < ADB_START_WAIT => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("adb.exe did not start the server in time".into());
            }
        }
    }
    adb::devices().map_err(|e| e.to_string())
}

/// What the menu of the `adb` button offers.
#[derive(Clone)]
enum AdbChoice {
    /// The shared storage (`/sdcard`).
    Files(adb::Device),
    /// The whole file system, from `/`.
    Root(adb::Device),
    Console(adb::Device),
    Settings,
}

/// The `Server` that stands for a device: its key is its name, so that the places of its
/// files can find it again (see `MainWindow::server_of`).
pub(super) fn device_server(key: &str) -> Server {
    Server {
        name: key.to_string(),
        host: key.to_string(),
        adb: true,
        ..Server::default()
    }
}

impl MainWindow {
    /// The console window of panel `idx`, if its active tab is a console.
    pub(super) fn console_hwnd(&self, idx: usize) -> Option<HWND> {
        let st = self.panels[idx].try_st()?;
        st.terminal.as_ref().map(Terminal::hwnd)
    }

    /// The window of panel `idx` that takes the keyboard: the list, or the console.
    pub(super) fn focus_hwnd(&self, idx: usize) -> HWND {
        self.console_hwnd(idx)
            .unwrap_or_else(|| self.panels[idx].list())
    }

    /// Where a console goes in panel `idx`.
    fn console_rect(&self, idx: usize) -> RECT {
        let r = self.panels[idx].rects.get();
        RECT {
            bottom: r.footer.bottom,
            ..r.list
        }
    }

    /// Shows the list or the console of panel `idx`, whichever its active tab has, and hides
    /// the rest.
    pub(super) fn show_tab_window(&self, idx: usize) {
        let panel = &self.panels[idx];
        let shown = self.console_hwnd(idx);
        let hidden: Vec<HWND> = match panel.tabs.try_borrow() {
            Ok(tabs) => tabs
                .iter()
                .filter_map(|t| t.terminal.as_ref().map(Terminal::hwnd))
                .filter(|h| Some(*h) != shown)
                .collect(),
            Err(_) => return,
        };
        let rc = self.console_rect(idx);
        // SAFETY: valid child HWNDs; no borrow is held over the messages this sends.
        unsafe {
            if let Some(h) = shown {
                let _ = MoveWindow(
                    h,
                    rc.left,
                    rc.top,
                    rc.right - rc.left,
                    rc.bottom - rc.top,
                    true,
                );
                let _ = ShowWindow(h, SW_SHOWNA);
            }
            let list = panel.list();
            if !list.is_invalid() {
                let _ = ShowWindow(list, if shown.is_some() { SW_HIDE } else { SW_SHOWNA });
            }
            for h in hidden {
                let _ = ShowWindow(h, SW_HIDE);
            }
        }
        // The list's own scroll bars come and go with it.
        self.sync_list_bars(idx);
    }

    /// The keyboard goes to what panel `idx` shows now, if it is the active panel.
    pub(super) fn refocus(&self, idx: usize) {
        if self.active.get() == idx {
            self.activate(idx);
        }
    }

    /// Makes a tab with files the active one of panel `idx`, if a console is: the nearest,
    /// or a new one in the console's folder.
    pub(super) fn leave_console(&self, idx: usize) {
        if self.console_hwnd(idx).is_none() {
            return;
        }
        let nearest = {
            let panel = &self.panels[idx];
            let at = panel.active_tab.get();
            let tabs = panel.tabs.borrow();
            (0..tabs.len())
                .filter(|i| tabs[*i].terminal.is_none())
                .min_by_key(|i| i.abs_diff(at))
        };
        match nearest {
            Some(tab) => self.switch_tab(idx, tab),
            None => self.new_tab(idx),
        }
    }

    /// Opens a console in a new tab of panel `idx`.
    fn open_console(&self, idx: usize, spec: Spec, name: &str) {
        let opened = {
            let theme = self.theme.borrow();
            let rect = self.console_rect(idx);
            Terminal::open(self.hwnd(), rect, spec, name, &theme, &self.dark)
        };
        let terminal = match opened {
            Ok(t) => t,
            Err(e) => {
                self.set_error(idx, format!("{name}: {e}"));
                return;
            }
        };
        let panel = &self.panels[idx];
        let mut tab = TabState::new();
        // The folder the console is about: what F5 of the other panel copies to.
        let folder = panel.st().disk_folder();
        tab.lazy = folder.map(|f| (f, NavOpts::default()));
        tab.terminal = Some(terminal);
        let title = tab.strip_title();
        let at = panel.active_tab.get() + 1;
        panel.tabs.borrow_mut().insert(at, tab);
        tabs::insert(panel.tab_strip.get(), at, &title);
        self.park_active_tab(idx);
        panel.active_tab.set(at);
        self.show_active_tab(idx);
        self.activate(idx);
    }

    /// WM_APP_TERMINAL: what the console `hwnd` reports.
    pub(super) fn on_terminal(&self, note: Note, hwnd: HWND) {
        let place = self.panels.iter().enumerate().find_map(|(idx, p)| {
            let tabs = p.tabs.try_borrow().ok()?;
            let tab = tabs
                .iter()
                .position(|t| t.terminal.as_ref().is_some_and(|t| t.hwnd() == hwnd))?;
            Some((idx, tab))
        });
        let Some((idx, tab)) = place else {
            return; // closed meanwhile
        };
        match note {
            Note::Focus => {
                if self.panels[idx].active_tab.get() == tab {
                    self.active.set(idx);
                    self.invalidate_chrome(0);
                    self.invalidate_chrome(1);
                }
            }
            Note::Title => {
                self.update_tab_title(idx, tab);
                self.invalidate_chrome(idx);
            }
            Note::NextTab => self.cycle_tab(idx, false),
            Note::PrevTab => self.cycle_tab(idx, true),
            Note::OtherPanel => self.activate(1 - idx),
            Note::CloseTab => self.close_tab(idx, tab),
        }
    }

    /// The program of the console in tab `tab` of panel `idx` still runs: asks whether to
    /// close it. True: close.
    pub(super) fn ask_close_console(&self, idx: usize, tab: usize) -> bool {
        let running = {
            let tabs = self.panels[idx].tabs.borrow();
            let terminal = tabs.get(tab).and_then(|t| t.terminal.as_ref());
            terminal.filter(|t| t.running()).map(Terminal::title)
        };
        let Some(title) = running else {
            return true;
        };
        self.ask_yes_no(&format!("{title} is still running. Close it?"))
    }

    /// Asks before exit when consoles run. True: go on.
    pub(super) fn ask_consoles(&self) -> bool {
        let running: usize = self
            .panels
            .iter()
            .map(|p| {
                let tabs = p.tabs.borrow();
                let of = tabs.iter().filter_map(|t| t.terminal.as_ref());
                of.filter(|t| t.running()).count()
            })
            .sum();
        match running {
            0 => true,
            1 => self.ask_yes_no("A console is still running. Exit and end it?"),
            n => self.ask_yes_no(&format!(
                "{n} consoles are still running. Exit and end them?"
            )),
        }
    }

    fn ask_yes_no(&self, question: &str) -> bool {
        let text = wide(question);
        // SAFETY: valid owner and NUL-terminated strings; no borrow is held over the modal
        // loop.
        let answer = unsafe {
            crate::util::message_box(
                Some(self.hwnd()),
                PCWSTR(text.as_ptr()),
                APP_TITLE,
                MB_YESNO | MB_ICONQUESTION,
            )
        };
        answer == IDYES
    }

    /// The theme or the DPI changed.
    pub(super) fn theme_consoles(&self) {
        let theme = self.theme.borrow();
        for p in &self.panels {
            for t in p.tabs.borrow().iter() {
                if let Some(t) = &t.terminal {
                    t.apply_theme(&theme, &self.dark);
                }
            }
        }
    }

    // ----- the ssh button ------------------------------------------------------------------

    /// The servers of the ssh configuration, then ours.
    pub(super) fn servers(&self) -> Vec<Server> {
        let config = std::env::var("USERPROFILE")
            .ok()
            .and_then(|home| std::fs::read(format!(r"{home}\.ssh\config")).ok())
            .map(|b| remote::config_hosts(&String::from_utf8_lossy(&b)))
            .unwrap_or_default();
        let own = self.settings.borrow().servers.clone();
        config.into_iter().chain(own).collect()
    }

    /// The menu of the `ssh` button of panel `idx`.
    pub(super) fn ssh_menu(&self, idx: usize) {
        let servers = self.servers();
        // What an id of the menu (from 1) means.
        let mut choices: Vec<Choice> = Vec::new();
        let r = self.panels[idx].rects.get().drivebar;
        let button = {
            let drives = self.drives.borrow();
            drivebar::layout(r, &drives, self.dpi())
                .into_iter()
                .find(|(slot, _)| *slot == DriveSlot::Ssh)
                .map_or(r, |(_, rc)| rc)
        };
        let mut pt = POINT {
            x: button.left,
            y: button.bottom,
        };
        // SAFETY: the menu is created, shown and destroyed here; it copies the labels.
        // TrackPopupMenu re-enters wndproc: no borrow is held.
        let picked = unsafe {
            let _ = ClientToScreen(self.hwnd(), &mut pt);
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let mut add = |to: HMENU, label: &str, choice: Choice| {
                choices.push(choice);
                let label = wide(label);
                let _ = AppendMenuW(to, MF_STRING, choices.len(), PCWSTR(label.as_ptr()));
            };
            for server in &servers {
                let Ok(sub) = CreatePopupMenu() else {
                    continue;
                };
                add(sub, "&Files", Choice::Files(server.clone()));
                add(sub, "&Console", Choice::Console(server.clone()));
                let label = wide(&server.label().replace('&', "&&"));
                let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, PCWSTR(label.as_ptr()));
            }
            if !servers.is_empty() {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            }
            add(menu, "PowerShell", Choice::PowerShell);
            add(menu, "Command Prompt", Choice::Cmd);
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            add(menu, "Servers...", Choice::Servers);
            let picked = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN,
                pt.x,
                pt.y,
                None,
                self.hwnd(),
                None,
            );
            let _ = DestroyMenu(menu);
            picked.0 as usize
        };
        let choice = picked
            .checked_sub(1)
            .and_then(|i| choices.into_iter().nth(i));
        match choice {
            Some(Choice::Files(server)) => self.open_server(idx, server),
            Some(Choice::Console(server)) => self.ssh_console(idx, &server, None),
            Some(Choice::PowerShell) => self.local_console(idx, true),
            Some(Choice::Cmd) => self.local_console(idx, false),
            Some(Choice::Servers) => self.edit_servers(),
            None => self.activate(idx),
        }
    }

    /// A console on the server of `place`, in its folder.
    pub(super) fn server_console(&self, idx: usize, place: &WPath) {
        let (Some(server), Some((_, path))) = (self.server_of(place), remote::split_place(place))
        else {
            self.set_error(idx, "This server is not in the list any more".into());
            return;
        };
        if server.adb {
            self.adb_ask(
                idx,
                AdbRequest::Console {
                    key: server.host,
                    path,
                },
            );
            return;
        }
        self.ssh_console(idx, &server, Some(&path));
    }

    // ----- the adb button ------------------------------------------------------------------

    /// The adb.exe to use, as Options and the machine have it.
    fn adb_exe(&self) -> Option<String> {
        programs::adb(&self.settings.borrow().adb)
    }

    /// Asks the ADB server for its devices on a thread (it may have to be started, and that
    /// takes seconds); `on_adb_answer` goes on when they are known.
    fn adb_ask(&self, idx: usize, request: AdbRequest) {
        if self.adb_busy.replace(true) {
            return;
        }
        let exe = self.adb_exe();
        let tx = self.adb_tx.clone();
        let hwnd_raw = self.hwnd().0 as isize;
        let spawned = std::thread::Builder::new()
            .name("sc-adb".into())
            .spawn(move || {
                let devices = fetch_devices(exe);
                let _ = tx.send(AdbAnswer {
                    idx,
                    request,
                    devices,
                });
                post(hwnd_raw, WM_APP_ADB, 0, 0);
            });
        if spawned.is_err() {
            self.adb_busy.set(false);
            self.set_error(idx, "Cannot start a thread for adb".into());
        }
    }

    /// The devices are known (or why not): shows the menu or opens the console.
    pub(super) fn on_adb_answer(&self, answer: AdbAnswer) {
        self.adb_busy.set(false);
        let AdbAnswer {
            idx,
            request,
            devices,
        } = answer;
        if idx >= PANELS {
            return;
        }
        match request {
            AdbRequest::Menu => match devices {
                Ok(d) => self.adb_menu(idx, d, None),
                Err(why) => self.adb_menu(idx, Vec::new(), Some(why)),
            },
            AdbRequest::Console { key, path } => {
                let found = devices.and_then(|d| {
                    d.into_iter()
                        .find(|d| d.key() == key || d.serial == key)
                        .ok_or_else(|| "The device is not connected".to_string())
                });
                match found {
                    Ok(device) => self.adb_console(idx, &device, Some(&path)),
                    Err(why) => self.set_error(idx, why),
                }
            }
        }
    }

    /// The `adb` button of panel `idx` was pressed.
    pub(super) fn adb_button(&self, idx: usize) {
        self.adb_ask(idx, AdbRequest::Menu);
    }

    /// The menu of the `adb` button of panel `idx`: the devices, each with what to open.
    fn adb_menu(&self, idx: usize, devices: Vec<adb::Device>, problem: Option<String>) {
        let mut choices: Vec<AdbChoice> = Vec::new();
        let r = self.panels[idx].rects.get().drivebar;
        let button = {
            let drives = self.drives.borrow();
            drivebar::layout(r, &drives, self.dpi())
                .into_iter()
                .find(|(slot, _)| *slot == DriveSlot::Adb)
                .map_or(r, |(_, rc)| rc)
        };
        let mut pt = POINT {
            x: button.left,
            y: button.bottom,
        };
        // SAFETY: the menu is created, shown and destroyed here; it copies the labels.
        // TrackPopupMenu re-enters wndproc: no borrow is held.
        let picked = unsafe {
            let _ = ClientToScreen(self.hwnd(), &mut pt);
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let mut add = |to: HMENU, label: &str, flags: MENU_ITEM_FLAGS, choice: AdbChoice| {
                choices.push(choice);
                let label = wide(label);
                let _ = AppendMenuW(to, flags, choices.len(), PCWSTR(label.as_ptr()));
            };
            for device in &devices {
                let Ok(sub) = CreatePopupMenu() else {
                    continue;
                };
                let on = if device.is_ready() {
                    MF_STRING
                } else {
                    MF_STRING | MF_GRAYED
                };
                add(
                    sub,
                    "&Files (storage)",
                    on,
                    AdbChoice::Files(device.clone()),
                );
                add(sub, "File &system (/)", on, AdbChoice::Root(device.clone()));
                add(sub, "&Console", on, AdbChoice::Console(device.clone()));
                let label = wide(&device.label().replace('&', "&&"));
                let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, PCWSTR(label.as_ptr()));
            }
            if devices.is_empty() {
                let text = problem.as_deref().unwrap_or(
                    "No devices: connect one, turn on USB debugging and allow this computer",
                );
                let text = wide(&text.replace('&', "&&"));
                let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(text.as_ptr()));
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            add(menu, "Options...", MF_STRING, AdbChoice::Settings);
            let picked = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN,
                pt.x,
                pt.y,
                None,
                self.hwnd(),
                None,
            );
            let _ = DestroyMenu(menu);
            picked.0 as usize
        };
        let choice = picked
            .checked_sub(1)
            .and_then(|i| choices.into_iter().nth(i));
        match choice {
            Some(AdbChoice::Files(d)) => self.open_server(idx, device_server(&d.key())),
            Some(AdbChoice::Root(d)) => {
                self.open_server_at(idx, device_server(&d.key()), Some(b"/"))
            }
            Some(AdbChoice::Console(d)) => self.adb_console(idx, &d, None),
            Some(AdbChoice::Settings) => self.show_settings(),
            None => self.activate(idx),
        }
    }

    /// A shell of the device in a new tab of panel `idx`, in its folder `path` if given.
    fn adb_console(&self, idx: usize, device: &adb::Device, path: Option<&[u8]>) {
        let Some(exe) = self.adb_exe() else {
            self.set_error(idx, "adb.exe not found: give its path in Options".into());
            return;
        };
        let mut args = vec!["-s".to_string(), device.serial.clone(), "shell".to_string()];
        if let Some(path) = path {
            // A terminal, though a command is given; the shell stays after the `cd`.
            args.push("-t".into());
            let dir = adb::shell_quote(&String::from_utf8_lossy(path));
            args.push(format!("cd {dir} && exec sh"));
        }
        let spec = Spec {
            command_line: remote::command_line(&exe, &args),
            dir: std::env::var("USERPROFILE").ok(),
            env: vec![("TERM".into(), "xterm-256color".into())],
        };
        if conpty::available() {
            let name = if device.model.is_empty() {
                &device.serial
            } else {
                &device.model
            };
            self.open_console(idx, spec, &name.replace('_', " "));
        } else {
            let args = spec
                .command_line
                .strip_prefix(&format!("\"{exe}\" "))
                .unwrap_or_default()
                .to_string();
            let dir = spec.dir.and_then(|d| WPath::parse(&d));
            run_program(exe, args, dir);
        }
    }

    /// A console on `server` in a new tab of panel `idx`, in its folder `path` if given.
    fn ssh_console(&self, idx: usize, server: &Server, path: Option<&[u8]>) {
        let Some(ssh) = programs::ssh() else {
            self.set_error(
                idx,
                "ssh.exe not found: add the OpenSSH Client in Windows' optional features".into(),
            );
            return;
        };
        let mut args = server.ssh_args();
        if let Some(path) = path {
            args.insert(0, "-t".into()); // a terminal, though a command is given
            args.push(remote::shell_in(path));
        }
        let spec = Spec {
            command_line: remote::command_line(&ssh, &args),
            dir: std::env::var("USERPROFILE").ok(),
            // What the server is told about us.
            env: vec![("TERM".into(), "xterm-256color".into())],
        };
        if conpty::available() {
            self.open_console(idx, spec, server.label());
        } else {
            let args = spec
                .command_line
                .strip_prefix(&format!("\"{ssh}\" "))
                .unwrap_or_default()
                .to_string();
            let dir = spec.dir.and_then(|d| WPath::parse(&d));
            run_program(ssh, args, dir);
        }
    }

    /// A shell in a new tab of panel `idx`, in the panel's folder.
    fn local_console(&self, idx: usize, powershell: bool) {
        if !conpty::available() {
            self.open_shell(idx, powershell);
            return;
        }
        let dir = self.panels[idx].st().disk_folder();
        let shell = if powershell {
            programs::locate("pwsh.exe", None)
                .or_else(|| programs::system_program(r"WindowsPowerShell\v1.0\powershell.exe"))
        } else {
            programs::comspec()
        };
        let Some(shell) = shell else {
            self.set_error(idx, "The shell is not found".into());
            return;
        };
        let (args, name) = if powershell {
            (vec!["-NoLogo".to_string()], "PowerShell")
        } else {
            (Vec::new(), "cmd")
        };
        let spec = Spec {
            command_line: remote::command_line(&shell, &args),
            // A network place is no folder to start in.
            dir: dir
                .filter(|d| d.net_level().is_none())
                .map(|d| d.to_string()),
            env: Vec::new(),
        };
        self.open_console(idx, spec, name);
    }

    /// The list of our own servers.
    fn edit_servers(&self) {
        let own = self.settings.borrow().servers.clone();
        // No borrow is held: the dialog's modal loop re-enters our window procedure.
        let edited = server_dialog::show(self.hwnd(), &self.dark, self.dialog_colors(), &own);
        if let Some(edited) = edited
            && edited != own
        {
            self.settings.borrow_mut().servers = edited;
            self.save_settings_soon(); // a failure is shown when it is known
        }
    }
}
