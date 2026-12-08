//! UI-free copy/move engine. Pure rules live in [`names`].

pub mod file;
pub mod job;
pub mod names;
pub mod plan;
pub mod queue;

pub use job::{
    ArchiveEdit, ConflictInfo, E_LINK_UNCHECKED, E_SAME_FILE, ErrorAnswer, ErrorInfo, JobEvent,
    JobHandle, JobSpec, JobState, Progress, Summary, start,
};
pub use queue::JobQueue;

use crate::path::WPath;

/// Whether the operation keeps or removes the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Copy,
    Move,
}

/// Policy applied when the destination already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverwriteMode {
    #[default]
    Ask,
    OverwriteAll,
    SkipAll,
    OverwriteOlder,
    RenameAll,
}

/// Where the items go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A folder (created if missing); items keep their names.
    Into(WPath),
    /// The full new path of a single item.
    As(WPath),
}

/// The user's answer to a conflict prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictAnswer {
    Overwrite,
    OverwriteAll,
    Skip,
    SkipAll,
    OverwriteAllOlder,
    Rename,
    RenameAll,
    Cancel,
}
