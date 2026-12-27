//! What a call did to the workspace, in the words a report uses.

use std::fmt;

use serde::{Deserialize, Serialize};
use trogonai_harness_contracts::mutation::{FileTargetDisposition, ResolvedFileMutationTargets, TraversalScope};
use trogonai_harness_contracts::{ChangedPaths, FileChangeKind};
use trogonai_harness_text::TerminalSafe;

use crate::constants::MAX_REPORTED_PATH_BYTES;

/// A path as the report of a change names it: relative to the workspace for an
/// entry inside it, and in full for one outside.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ChangedPath(String);

impl ChangedPath {
    /// The path as a report names it.
    #[must_use]
    pub fn new(path: impl Into<String>) -> Self {
        Self(path.into())
    }

    /// The path itself, as it was named.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ChangedPath {
    /// A path is the model's or the file system's text, so what could end a
    /// line or steer a terminal is encoded, and one too long to read is cut.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(TerminalSafe::encode(self.0.as_bytes(), MAX_REPORTED_PATH_BYTES).as_str())
    }
}

/// One change to the workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum FileChange {
    /// A file that was not there.
    Created {
        /// The new file.
        path: ChangedPath,
    },
    /// New contents for a file that was there.
    Edited {
        /// The file.
        path: ChangedPath,
    },
    /// A directory that was not there, with its missing parents.
    DirectoryCreated {
        /// The new directory.
        path: ChangedPath,
    },
    /// An entry that is gone.
    Removed {
        /// Where it was.
        path: ChangedPath,
    },
    /// An entry that moved.
    Renamed {
        /// Where it was.
        from: ChangedPath,
        /// Where it is.
        to: ChangedPath,
    },
    /// A file written over another path as well.
    Copied {
        /// What was copied.
        from: ChangedPath,
        /// Where the copy is.
        to: ChangedPath,
    },
}

impl FileChange {
    /// The change of content whose target was proven as `targets`.
    pub(crate) fn proven(targets: &ResolvedFileMutationTargets) -> Self {
        let path = proven_path(targets);
        let exists = targets.items().iter().any(|target| {
            target.disposition == FileTargetDisposition::TargetEntry && target.expected_identity.is_some()
        });
        if exists {
            Self::Edited { path }
        } else {
            Self::Created { path }
        }
    }

    /// The change of kind `kind` a call named `paths` for, whose target
    /// `exists` before it runs.
    pub(crate) fn named(kind: FileChangeKind, paths: ChangedPaths<'_>, exists: bool) -> Self {
        let (from, to) = match paths {
            ChangedPaths::One(path) => (ChangedPath::new(path), ChangedPath::new(path)),
            ChangedPaths::Between { from, to } => (ChangedPath::new(from), ChangedPath::new(to)),
        };
        match kind {
            FileChangeKind::Write if !exists => Self::Created { path: to },
            FileChangeKind::Write | FileChangeKind::Edit => Self::Edited { path: to },
            FileChangeKind::CreateDirectory => Self::DirectoryCreated { path: to },
            FileChangeKind::Remove => Self::Removed { path: to },
            FileChangeKind::Rename => Self::Renamed { from, to },
            FileChangeKind::Copy => Self::Copied { from, to },
        }
    }
}

impl FileChange {
    /// What the change is about, for a line that cannot say it happened.
    #[must_use]
    pub fn subject(&self) -> String {
        match self {
            Self::Created { path }
            | Self::Edited { path }
            | Self::DirectoryCreated { path }
            | Self::Removed { path } => path.to_string(),
            Self::Renamed { from, to } | Self::Copied { from, to } => format!("{from} to {to}"),
        }
    }
}

impl fmt::Display for FileChange {
    /// What happened, as a line of a report.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Created { path } => write!(f, "created {path}"),
            Self::Edited { path } => write!(f, "edited {path}"),
            Self::DirectoryCreated { path } => write!(f, "created directory {path}"),
            Self::Removed { path } => write!(f, "removed {path}"),
            Self::Renamed { from, to } => write!(f, "renamed {from} to {to}"),
            Self::Copied { from, to } => write!(f, "copied {from} to {to}"),
        }
    }
}

/// Where the proven target is, as the person who approved it was shown it.
fn proven_path(targets: &ResolvedFileMutationTargets) -> ChangedPath {
    let canonical = targets.canonical_target_path();
    if targets.anchor().scope == TraversalScope::External {
        return ChangedPath::new(canonical);
    }
    let start = (targets.anchor().path_end + 1).min(canonical.len());
    ChangedPath::new(canonical.get(start..).unwrap_or(canonical))
}

#[cfg(test)]
mod tests;
