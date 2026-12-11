//! What to offer the user when a call has to be asked about.
//!
//! Nothing here decides whether a call is allowed. These are the answers a
//! person may pick from, which is why every one of them is a [`SessionGrant`]
//! that means the same thing as one the user typed.

use std::path::Path;

use trogonai_harness_types::ToolName;

use crate::grant::{SessionGrant, grant_pattern_for};
use crate::pattern::DirectoryTreePattern;
use crate::rule::PermissionName;
use crate::target::TargetKind;

mod constants;
pub use constants::PATH_ALWAYS_PERMISSIONS;

/// How far past the exact call an approval may be offered.
///
/// The caller decides this because it takes a filesystem to answer: whether the
/// target lies in the workspace, and if it does not, which directory holds it.
/// Nothing in this crate reaches for one.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum GrantBreadth {
    /// Offer only the target the call named.
    #[default]
    ThisTargetOnly,
    /// The target is inside this workspace root.
    Workspace(DirectoryTreePattern),
    /// The target is outside every root, and this directory holds it.
    Outside(DirectoryTreePattern),
}

impl GrantBreadth {
    /// The breadth for a call, given where its target turned out to be.
    ///
    /// `holder` is the directory an outside target lives in: the target itself
    /// when it is a directory, otherwise its parent. A target inside the
    /// workspace does not consult it.
    ///
    /// An empty workspace root bounds nothing, so it is treated as no workspace at all rather
    /// than as a root every path is inside.
    #[must_use]
    pub fn resolve(kind: TargetKind, workspace: Option<&Path>, target: &Path, holder: Option<&Path>) -> Self {
        if !kind.is_path() {
            return Self::ThisTargetOnly;
        }
        if let Some(root) = workspace.filter(|root| !root.as_os_str().is_empty() && target.starts_with(root)) {
            return Self::Workspace(DirectoryTreePattern::for_directory(root));
        }
        if !target.is_absolute() {
            return Self::ThisTargetOnly;
        }
        match holder {
            Some(directory) => Self::Outside(DirectoryTreePattern::for_directory(directory)),
            None => Self::ThisTargetOnly,
        }
    }
}

/// The grants to offer for a call the user has to answer.
#[must_use]
pub fn suggested_grants(tool: &ToolName, target: &str, breadth: &GrantBreadth) -> Vec<SessionGrant> {
    let permission = PermissionName::for_tool(tool);
    let pattern = grant_pattern_for(tool, target);

    grants_under(permission, pattern, breadth)
}

/// The grants to offer for a prepared change to a file.
///
/// A file mutation is judged under the builtin `edit` category whichever tool
/// declared it, because the declaration, not the tool's name, is what makes
/// the call a change to a file. Offering a grant under the tool's own name
/// would not cover the next call to the same declared contract.
#[must_use]
pub fn suggested_file_mutation_grants(target: &str, breadth: &GrantBreadth) -> Vec<SessionGrant> {
    grants_under(PermissionName::new("edit"), target, breadth)
}

fn grants_under(permission: PermissionName, pattern: &str, breadth: &GrantBreadth) -> Vec<SessionGrant> {
    if permission.as_str() == "bash" {
        return vec![SessionGrant::new("bash", pattern)];
    }

    match breadth {
        GrantBreadth::ThisTargetOnly => vec![SessionGrant::exact(permission.as_str(), pattern)],
        GrantBreadth::Workspace(tree) => PATH_ALWAYS_PERMISSIONS
            .iter()
            .map(|name| SessionGrant::new(*name, tree.to_string()))
            .collect(),
        GrantBreadth::Outside(tree) => {
            vec![SessionGrant::new(permission.as_str(), tree.to_string())]
        }
    }
}

#[cfg(test)]
mod tests;
