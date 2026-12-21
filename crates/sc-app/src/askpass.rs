//! Asking for a password when `ssh.exe` needs one and has no console: ssh starts the program
//! named in `SSH_ASKPASS` with its question as the argument, and reads the answer from the
//! program's output. That program is our own exe, told apart by an environment variable only
//! the ssh we start gets; it shows the question, answers, and ends.
//!
//! Nothing is kept: the answer goes to ssh and nowhere else.

use crate::darkmode::{self, DarkMode};
use crate::dialog::{self, DialogColors};
use crate::theme::{DARK, LIGHT};
use crate::util::wide;
use std::io::Write;
use std::process::Command;
use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

/// Holds the name of the event that says the user cancelled.
const VARIABLE: &str = "RUSTCOMMANDER_ASKPASS";

/// Makes `ssh` (about to be started) ask through us. `cancel`: the name of an event, set when
/// the user cancels.
pub fn hand_to(ssh: &mut Command, cancel: &str) {
    if let Ok(exe) = std::env::current_exe() {
        ssh.env("SSH_ASKPASS", exe)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env(VARIABLE, cancel);
    }
}

/// When ssh started us to ask something: asks it and gives the exit code. None: an ordinary
/// start.
pub fn run() -> Option<i32> {
    let cancel = std::env::var(VARIABLE).ok()?;
    let question = std::env::args().nth(1).unwrap_or_default();
    // "Touch your key": only shown while it waits, nothing to answer.
    if std::env::var("SSH_ASKPASS_PROMPT").is_ok_and(|p| p == "none") {
        return Some(0);
    }
    let Some(mut answer) = ask(&question) else {
        let name = wide(&cancel);
        // SAFETY: NUL-terminated name; the handle lives as long as this process.
        unsafe {
            if let Ok(event) = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(name.as_ptr())) {
                let _ = SetEvent(event);
            }
        }
        return Some(1);
    };
    answer.push('\n');
    let done = std::io::stdout().write_all(answer.as_bytes());
    zeroize::Zeroize::zeroize(&mut answer);
    Some(i32::from(done.is_err()))
}

/// A question to be answered yes or no: whether to trust a server.
fn is_yes_no(question: &str) -> bool {
    question.contains("(yes/no")
}

/// The question as it is shown: ssh adds how to type the answer, which buttons replace.
fn shown(question: &str) -> String {
    match question.find("(yes/no") {
        Some(at) => format!("{}?", question[..at].trim_end().trim_end_matches('?')),
        None => question.trim().to_string(),
    }
}

/// None: cancelled.
fn ask(question: &str) -> Option<String> {
    let text = shown(question);
    if is_yes_no(question) {
        let text = wide(&text);
        // SAFETY: NUL-terminated strings that outlive the call.
        let answer = unsafe {
            crate::util::message_box(
                None,
                PCWSTR(text.as_ptr()),
                w!("SSH"),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_TOPMOST | MB_SETFOREGROUND,
            )
        };
        return Some(if answer == IDYES { "yes" } else { "no" }.to_string());
    }
    let is_dark = darkmode::system_prefers_dark();
    let dark = DarkMode::new(true);
    dark.set_app_dark(is_dark);
    let p = if is_dark { DARK } else { LIGHT };
    let colors = DialogColors {
        dark: is_dark,
        bg: p.status_bg,
        text: p.text,
        edit_bg: p.panel_bg,
        sel_bg: p.active_bg,
        sel_text: p.active_text,
    };
    dialog::secret(&dark, colors, "SSH", &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_of_ssh() {
        let host = "The authenticity of host 'nas (10.0.0.2)' can't be established.\n\
                    ED25519 key fingerprint is SHA256:abc.\n\
                    Are you sure you want to continue connecting (yes/no/[fingerprint])? ";
        assert!(is_yes_no(host));
        assert!(shown(host).ends_with("continue connecting?"));
        assert!(shown(host).contains("SHA256:abc"));
        assert!(!is_yes_no("me@nas's password: "));
        assert_eq!(shown("me@nas's password: "), "me@nas's password:");
    }
}
