//! Alt+F5: packing the selection into a new archive (or a zip to add to). The dialog is in
//! `pack_dialog`; the job, a copy job with a pack description, in `sc_core::copy`.

use super::*;
use crate::pack_dialog::{self, PackChoice};
use sc_core::archive::pack::{PackFormat, PackOptions, format_of_name};

impl MainWindow {
    /// Alt+F5, Files > Pack...
    pub(super) fn pack(&self, idx: usize) {
        if self.exiting.get() || self.refuse_in_network(idx) {
            return;
        }
        let in_archive = self.panels[idx].st().archive.is_some();
        let Some((base, names)) = self.selection(idx) else {
            return;
        };
        if in_archive || base.is_remote() {
            self.set_error(idx, "Pack: only files on disk can be packed".into());
            return;
        }
        let (files, folders) = self.count_kinds(idx, &names);
        let single = match names.as_slice() {
            [one] => Some(String::from_utf16_lossy(one)),
            _ => None,
        };
        let prompt = pack_dialog::prompt(single.as_deref(), files, folders);
        // The other panel's folder, if it is one on disk; else this one.
        let other = self.panels[1 - idx].st().model.path().cloned();
        let folder = match other {
            Some(p) if !p.is_remote() && self.archive_location(&p).is_none() => p,
            _ => base.clone(),
        };
        let base_name = base
            .parent()
            .map(|(_, n)| String::from_utf16_lossy(&n))
            .unwrap_or_default();
        let last = self.pack_last.get();
        let mut choice = PackChoice {
            target: pack_dialog::default_target(
                &folder_text(&folder.to_string()),
                single
                    .as_deref()
                    .map(|s| (s, wpath_is_dir(&base.join(&names[0])))),
                &base_name,
                last.0,
            ),
            format: last.0,
            level: last.1,
            encrypt: false,
            moving: last.2,
            queue: false,
        };
        let history = self.settings.borrow().copy_history.clone();
        // The dialog again after a refused name or a "No" to Replace, as it was left.
        let (target, password) = loop {
            let colors = self.dialog_colors();
            let Some(c) =
                pack_dialog::show(self.hwnd(), &self.dark, colors, &prompt, &history, &choice)
            else {
                return;
            };
            choice = c;
            self.pack_last
                .set((choice.format, choice.level, choice.moving));
            if choice.target.is_empty() {
                return;
            }
            let typed = names::expand_vars(&choice.target, &|v| std::env::var(v).ok());
            let Some(mut target) = WPath::parse(&copy_dialog::absolutize(&typed, &base)) else {
                self.set_error(idx, format!("Pack: not a path: {}", choice.target));
                return;
            };
            // A folder (picked from the history, say): the archive goes into it, named as offered.
            if wpath_is_dir(&target) {
                let offered = pack_dialog::default_target(
                    &folder_text(&target.to_string()),
                    single
                        .as_deref()
                        .map(|s| (s, wpath_is_dir(&base.join(&names[0])))),
                    &base_name,
                    choice.format,
                );
                match WPath::parse(&offered) {
                    Some(t) => target = t,
                    None => continue,
                }
            }
            // The extension typed decides: "backup.zip" is a zip whatever was chosen.
            if let Some(typed_format) = format_of_name(&target.to_string()) {
                choice.format = typed_format;
            }
            if choice.encrypt && !choice.format.encrypts() {
                let name = choice.format.name();
                self.message(&format!("A {name} archive cannot be encrypted."));
                continue;
            }
            let exists = std::fs::metadata(target.to_extended_os()).is_ok();
            if exists
                && choice.format != PackFormat::Zip
                && !self.confirm(&format!("Replace {target}?"))
            {
                continue;
            }
            let password = if choice.encrypt {
                match dialog::new_password(self.hwnd(), &self.dark, self.dialog_colors()) {
                    Some(p) => Some(p),
                    None => continue,
                }
            } else {
                None
            };
            break (target, password);
        };
        self.remember_copy_target(&target.to_string());
        let spec = JobSpec {
            kind: if choice.moving {
                Kind::Move
            } else {
                Kind::Copy
            },
            sources: names.iter().map(|n| base.join(n)).collect(),
            source_archive: None,
            password: None,
            target_archive: Some(target.clone()),
            pack: Some(PackOptions {
                format: choice.format,
                level: choice.level,
                password,
            }),
            archive_edit: None,
            remote: None,
            target: Target::Into(target),
            mask: MaskSet::parse_names("*.*"),
            mode: OverwriteMode::Ask,
        };
        self.start_copy_job(idx, base, spec, choice.queue);
    }

    /// A Yes / No question over the main window.
    fn confirm(&self, text: &str) -> bool {
        let text = wide(text);
        // SAFETY: NUL-terminated strings that outlive the call.
        let answer = unsafe {
            crate::util::message_box(
                Some(self.hwnd()),
                PCWSTR(text.as_ptr()),
                APP_TITLE,
                MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
            )
        };
        answer == IDYES
    }

    /// A note over the main window.
    fn message(&self, text: &str) {
        let text = wide(text);
        // SAFETY: NUL-terminated strings that outlive the call.
        unsafe {
            crate::util::message_box(
                Some(self.hwnd()),
                PCWSTR(text.as_ptr()),
                APP_TITLE,
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }
}
