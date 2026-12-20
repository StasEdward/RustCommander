//! GitHub release metadata, version comparison and check scheduling.
mod release;
mod schedule;
pub use release::{
    MAX_ANSWER, REPO, Release, Version, allowed_url, newer_than, notes_markdown, parse_releases,
    release_page, releases_url,
};
pub use schedule::{CHECK_INTERVAL_SECS, UpdateSettings, banner_for, check_at_start, check_due};
