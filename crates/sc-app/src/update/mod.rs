//! Updating the app from its GitHub Releases: the network, the banner and the restart.
//! What needs no window or network is in `sc_core::update`.

// Wired into the window by the next commits of this feature; until then unused.
#![allow(dead_code)]

pub mod banner;
pub mod http;
pub mod worker;

use sc_core::update::{Release, Version};
use std::path::PathBuf;

/// Where an update stands; the banner shows it.
#[derive(Debug, Clone, Default)]
pub enum State {
    /// Nothing to show.
    #[default]
    Idle,
    /// A newer release is out.
    Available(Release),
    /// Its zip is being downloaded and checked.
    Downloading {
        release: Release,
        done: u64,
        total: Option<u64>,
        cancel: http::Cancel,
    },
    /// The new exe waits next to the running one; it is swapped in when the app exits.
    Ready { release: Release, new_exe: PathBuf },
    /// Updating to `release` failed.
    Failed { release: Release, error: String },
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dev_build_is_not_a_release_build() {
        // Tests are never built by the release workflow.
        assert!(!is_release_build());
        assert_eq!(current_version().to_string(), env!("CARGO_PKG_VERSION"));
    }
}
