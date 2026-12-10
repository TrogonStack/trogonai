//! How far a read reaches, for the file tools that may look outside the workspace.
//!
//! Those tools need no approval, which is right inside the workspace and wrong
//! everywhere else: a read of `~/.ssh` would otherwise go through on the same
//! footing as a read of `src/lib.rs`. Dependency sources are the exception
//! agents need most, so they stay as free as the workspace.

use std::path::Path;

use trogonai_harness_permissions::credential_path::holds_credentials;
use trogonai_harness_permissions::target::CallTargets;
use trogonai_harness_workspace::AccessScope;

use crate::auto_review::path_contains_component_sequence;

mod constants;
use constants::DEPENDENCY_LOCATIONS;

/// Where the furthest target of a read lands.
///
/// Ordered by how much it takes to admit, so the reach of a call is the
/// largest reach of its targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReadReach {
    /// Inside a directory the session may reach, or in a dependency's sources.
    Workspace,
    /// Somewhere else on the machine: the reviewer, a person, or a rule decides.
    Outside,
    /// Where credentials are kept: a person decides, or a rule a person wrote.
    Secret,
}

impl ReadReach {
    /// The furthest reach among a call's targets.
    #[must_use]
    pub fn of(scope: &AccessScope, targets: &CallTargets) -> Self {
        targets
            .iter()
            .map(|entry| Self::of_path(scope, Path::new(entry.target.as_str())))
            .max()
            .unwrap_or(Self::Workspace)
    }

    /// Where one resolved path lands.
    ///
    /// A credential location is one wherever it is, the workspace included, since
    /// a session started in a home directory has `~/.ssh` inside its scope.
    #[must_use]
    pub fn of_path(scope: &AccessScope, path: &Path) -> Self {
        if holds_credentials(path) {
            return Self::Secret;
        }
        let text = path.to_string_lossy();
        let in_dependency_sources = DEPENDENCY_LOCATIONS
            .iter()
            .any(|location| path_contains_component_sequence(&text, location));
        if scope.contains(path) || in_dependency_sources {
            return Self::Workspace;
        }
        Self::Outside
    }
}
