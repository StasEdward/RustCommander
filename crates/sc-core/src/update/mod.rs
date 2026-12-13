//! Updating the app from its GitHub Releases: everything that needs no window or network.
//!
//! The app asks GitHub for the latest releases (see `sc_app::update`), and this module
//! decides what they mean: which releases are newer, their notes, whether a check is due,
//! checking and unpacking a downloaded zip, and swapping the running exe by renaming.

mod package;
mod release;
mod schedule;
mod swap;

pub use package::{MAX_EXE, MAX_ZIP, extract_exe, parse_sha256_file, sha256_file};
pub use release::{
    MAX_ANSWER, REPO, Release, Version, allowed_url, newer_than, notes_markdown, parse_releases,
    release_page, releases_url,
};
pub use schedule::{CHECK_INTERVAL_SECS, UpdateSettings, banner_for, check_at_start, check_due};
pub use swap::{
    SwapError, Swapped, can_write_dir, cleanup, cleanup_temp_zips, old_path, pending_path, swap_in,
};
