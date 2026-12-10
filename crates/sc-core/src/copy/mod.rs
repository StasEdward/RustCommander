//! UI-free copy/move engine. Pure rules live in [`names`].

pub mod file;
pub mod job;
pub mod names;
pub mod plan;
pub mod queue;

pub use job::{
    ArchiveEdit, ConflictInfo, E_LINK_UNCHECKED, E_REMOTE, E_SAME_FILE, ErrorAnswer, ErrorInfo,
    JobEvent, JobHandle, JobSpec, JobState, Progress, Summary, start,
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
    /// Synchronization: overwrite only a target older than the source by more than 2 s
    /// (`compare::TIME_TOLERANCE`), with the times read just before copying.
    OverwriteOlderSync,
}

/// Where the items go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A folder (created if missing); items keep their names.
    Into(WPath),
    /// The full new path of a single item.
    As(WPath),
    /// Each source (under `from`) goes to the same relative path under `to`: synchronizing
    /// two trees with an exact list of items.
    Mirror { from: WPath, to: WPath },
}

impl Target {
    /// Where `source` goes.
    pub fn dest_of(&self, source: &WPath) -> WPath {
        let leaf = || plan::leaf_name(source);
        match self {
            Target::Into(dir) => dir.join(&leaf()),
            Target::As(path) => path.clone(),
            Target::Mirror { from, to } => {
                let (s, f) = (source.as_wide(), from.as_wide());
                const SEP: u16 = b'\\' as u16;
                let start = if f.last() == Some(&SEP) {
                    f.len()
                } else {
                    f.len() + 1
                };
                let under = s.len() > start
                    && (f.last() == Some(&SEP) || s[f.len()] == SEP)
                    && crate::sort::cmp_ignore_case(&s[..f.len()], f).is_eq();
                if under {
                    to.join(&s[start..])
                } else {
                    to.join(&leaf())
                }
            }
        }
    }

    /// The folder the items go into (free space, refresh).
    pub fn folder(&self) -> WPath {
        match self {
            Target::Into(d) => d.clone(),
            Target::As(p) => p.parent().map_or_else(|| p.clone(), |(d, _)| d),
            Target::Mirror { to, .. } => to.clone(),
        }
    }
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
