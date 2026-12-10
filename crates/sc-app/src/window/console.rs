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
use sc_core::remote::{self, Server};

/// What the menu of the `ssh` button offers.
#[derive(Clone)]
enum Choice {
    Console(Server),
    PowerShell,
    Cmd,
    Servers,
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
        let title = tab.title();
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
            MessageBoxW(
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
    fn servers(&self) -> Vec<Server> {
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
        let mut choices: Vec<(String, Option<Choice>)> = servers
            .into_iter()
            .map(|s| (s.label().replace('&', "&&"), Some(Choice::Console(s))))
            .collect();
        if !choices.is_empty() {
            choices.push((String::new(), None));
        }
        choices.extend([
            ("PowerShell".to_string(), Some(Choice::PowerShell)),
            ("Command Prompt".to_string(), Some(Choice::Cmd)),
            (String::new(), None),
            ("Servers...".to_string(), Some(Choice::Servers)),
        ]);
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
            for (i, (label, choice)) in choices.iter().enumerate() {
                let _ = if choice.is_some() {
                    let label = wide(label);
                    AppendMenuW(menu, MF_STRING, i + 1, PCWSTR(label.as_ptr()))
                } else {
                    AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null())
                };
            }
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
            .and_then(|i| choices.into_iter().nth(i))
            .and_then(|(_, c)| c);
        match choice {
            Some(Choice::Console(server)) => self.ssh_console(idx, &server),
            Some(Choice::PowerShell) => self.local_console(idx, true),
            Some(Choice::Cmd) => self.local_console(idx, false),
            Some(Choice::Servers) => self.edit_servers(),
            None => self.activate(idx),
        }
    }

    /// A console on `server` in a new tab of panel `idx`.
    fn ssh_console(&self, idx: usize, server: &Server) {
        let ssh = programs::system_program(r"OpenSSH\ssh.exe")
            .or_else(|| programs::locate("ssh.exe", None));
        let Some(ssh) = ssh else {
            self.set_error(
                idx,
                "ssh.exe not found: add the OpenSSH Client in Windows' optional features".into(),
            );
            return;
        };
        let spec = Spec {
            command_line: remote::command_line(&ssh, &server.ssh_args()),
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
            let _ = self.save_settings(); // a failure is shown by save_settings
        }
    }
}
