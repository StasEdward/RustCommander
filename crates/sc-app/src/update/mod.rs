//! Updating the app from its GitHub Releases: version checks and the banner.
//! What needs no window or network is in `sc_core::update`.

pub mod banner;
pub mod http;
pub mod worker;

use sc_core::update::Version;

/// Whether this exe was built by the release workflow (which sets `RC_RELEASE_BUILD=1`).
/// Other builds report the version in `Cargo.toml` and do not look for updates by
/// themselves.
pub fn is_release_build() -> bool {
    option_env!("RC_RELEASE_BUILD") == Some("1")
}

/// The version of the running exe.
pub fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Version {
        major: 0,
        minor: 0,
        patch: 0,
    })
}

pub fn prompt_text(prompt: Option<Version>, current: Version, release_build: bool) -> String {
    let dev = if release_build {
        String::new()
    } else {
        format!("This is a development build ({}).\n\n", current.tag())
    };
    let body = match prompt {
        None => format!("You have the latest version ({}).", current.tag()),
        Some(v) => format!(
            "Rust Commander {} is available (you have {}).\n\nOpen the release on GitHub in your browser?",
            v.tag(),
            current.tag()
        ),
    };
    format!("{dev}{body}")
}

/// A check's result is answered like a manual one when it was asked for from the menu,
/// or when the menu asked while this (automatic) check was already running.
pub fn answer_as_manual(asked_manually: bool, manual_waiting: bool) -> bool {
    asked_manually || manual_waiting
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_dev_build_is_not_a_release_build() {
        // Tests are never built by the release workflow.
        assert!(!is_release_build());
        assert_eq!(current_version().to_string(), env!("CARGO_PKG_VERSION"));
    }
    #[test]
    fn a_manual_check_waiting_on_a_running_one_is_answered() {
        assert!(answer_as_manual(false, true));
        assert!(answer_as_manual(true, false));
        assert!(!answer_as_manual(false, false));
    }
    #[test]
    fn manual_check_offers_browser_for_new_release() {
        let cur = Version::parse("0.1.20").unwrap();
        assert!(
            prompt_text(Version::parse("0.1.23"), cur, true)
                .contains("Open the release on GitHub in your browser?")
        );
        assert_eq!(
            prompt_text(None, cur, true),
            "You have the latest version (v0.1.20)."
        );
    }
}
