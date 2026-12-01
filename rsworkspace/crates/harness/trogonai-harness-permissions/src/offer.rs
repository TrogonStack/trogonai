//! The one approval a file mutation can be answered with.
//!
//! A write that creates three directories on its way to a file produces four
//! permission targets, and offering the user four separate approvals to click
//! through is not an approval, it is a queue. This turns the whole proof into a
//! single offer: the grants that cover every target at once, plus the one
//! sentence describing how far they reach. If the targets cannot be covered by
//! one reach, there is no offer, because an offer that says less than it grants
//! is the failure this exists to prevent.

use std::path::{Path, PathBuf};

use trogonai_harness_contracts::mutation::{
    EvaluatedPermissionTarget, FileApprovalScope, FileKind, MAX_EXTERNAL_SCOPE_TAIL_BYTES, PolicyEvaluatedFileTargets,
    TraversalScope, is_mutation_tool,
};
use trogonai_harness_text::{PathTail, PathTailError};
use trogonai_harness_types::ToolName;

use crate::grant::SessionGrant;
use crate::pattern::{DirectoryTreePattern, GlobPattern};
use crate::suggestion::{GrantBreadth, PATH_ALWAYS_PERMISSIONS, suggested_grants};
use crate::target::TargetKind;

/// A single approval covering every target of one mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileGrantOffer {
    grants: Vec<SessionGrant>,
    scope: FileApprovalScope,
}

impl FileGrantOffer {
    /// What is recorded if the user accepts.
    #[must_use]
    pub fn grants(&self) -> &[SessionGrant] {
        &self.grants
    }

    /// What the user is told they are accepting.
    #[must_use]
    pub const fn scope(&self) -> &FileApprovalScope {
        &self.scope
    }
}

/// Why a mutation could not be reduced to one approval.
///
/// Every variant means the same thing to the caller: ask about this call the narrow way
/// instead.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FileGrantOfferError {
    /// The call is not a file mutation, so it has no proof to offer against.
    #[error("only a file mutation can be offered as a structured grant")]
    NotAMutationTool,
    /// A target's own permission is one no blanket path grant covers.
    #[error("`{permission}` is not a permission a path grant may carry")]
    PermissionNotOfferable {
        /// The permission that has no place in a path grant.
        permission: String,
    },
    /// The proof named no targets, so there is nothing to approve.
    #[error("a mutation with no targets has nothing to approve")]
    NothingToOffer,
    /// The reach cannot be written down as one literal directory.
    #[error("the approval's reach is a pattern rather than one directory")]
    ScopeIsNotOneDirectory,
    /// The grants cover more than the reach the user would be shown.
    #[error("the grants reach past the scope they would be described by")]
    GrantsReachPastTheScope,
    /// The directory's name does not fit in what the prompt can show.
    #[error("the external directory's name does not fit in {MAX_EXTERNAL_SCOPE_TAIL_BYTES} bytes")]
    ScopeNameTooLong,
    /// The reach is the filesystem root, which has no name to show.
    #[error("the filesystem root has no name an approval could be described by")]
    ScopeHasNoName,
}

/// The single approval covering every target in `targets`.
///
/// # Errors
///
/// Returns [`FileGrantOfferError`] when the targets cannot be covered by one
/// grant set that the scope honestly describes.
pub fn structured_file_grant_offer(
    workspace: Option<&Path>,
    tool: &ToolName,
    targets: &PolicyEvaluatedFileTargets,
) -> Result<FileGrantOffer, FileGrantOfferError> {
    if !is_mutation_tool(tool.as_str()) {
        return Err(FileGrantOfferError::NotAMutationTool);
    }

    let mut grants: Vec<SessionGrant> = Vec::new();
    for item in targets.items() {
        let path = targets.permission_path(item);
        let breadth = GrantBreadth::resolve(
            TargetKind::ExistingPath,
            workspace,
            Path::new(path),
            holder(item, Path::new(path)),
        );
        for grant in suggested_grants(tool, path, &breadth) {
            if !PATH_ALWAYS_PERMISSIONS.contains(&grant.permission.as_str()) {
                return Err(FileGrantOfferError::PermissionNotOfferable {
                    permission: grant.permission.as_str().to_owned(),
                });
            }
            merge(&mut grants, grant);
        }
    }
    if grants.is_empty() {
        return Err(FileGrantOfferError::NothingToOffer);
    }

    let scope = match targets.anchor().scope {
        TraversalScope::Workspace => workspace_scope(workspace, &grants)?,
        TraversalScope::External => external_scope(&grants)?,
    };
    Ok(FileGrantOffer { grants, scope })
}

/// The directory a grant for `path` would widen to, read off the proof.
///
/// Reading the answer off the proof instead means the offer describes the same filesystem the
/// policy decision was made against: a directory that appeared in between cannot widen the
/// offer past what the user was shown.
fn holder<'a>(item: &EvaluatedPermissionTarget, path: &'a Path) -> Option<&'a Path> {
    match item.expected_identity {
        Some(identity) if identity.kind == FileKind::Directory => Some(path),
        _ => path.parent(),
    }
}

/// Adds a grant, dropping whichever of it and its neighbours the other covers.
///
/// Only patterns under the same permission are compared: `edit` reaching a tree
/// says nothing about how far `read` reaches.
fn merge(grants: &mut Vec<SessionGrant>, candidate: SessionGrant) {
    let candidate_tree = grant_tree(&candidate);
    let mut index = 0;
    while index < grants.len() {
        if grants[index].permission != candidate.permission {
            index += 1;
            continue;
        }
        if grants[index] == candidate {
            return;
        }
        if grants[index].target_matching != candidate.target_matching {
            index += 1;
            continue;
        }
        let existing_tree = grant_tree(&grants[index]);
        if covers(existing_tree.as_ref(), candidate_tree.as_ref()) {
            return;
        }
        if covers(candidate_tree.as_ref(), existing_tree.as_ref()) {
            grants.remove(index);
            continue;
        }
        index += 1;
    }
    grants.push(candidate);
}

fn grant_tree(grant: &SessionGrant) -> Option<DirectoryTreePattern> {
    grant
        .target_matching
        .is_pattern()
        .then(|| DirectoryTreePattern::parse(&grant.pattern))
        .flatten()
}

/// Whether one tree pattern reaches everything another does.
///
/// A pattern that is not a tree pattern covers nothing and is covered by
/// nothing: comparing it by prefix would treat its wildcards as literal text.
fn covers(broader: Option<&DirectoryTreePattern>, narrower: Option<&DirectoryTreePattern>) -> bool {
    match (broader, narrower) {
        (Some(broader), Some(narrower)) => broader.contains(narrower),
        _ => false,
    }
}

/// The reach for a mutation inside the workspace, checked against the grants.
fn workspace_scope(
    workspace: Option<&Path>,
    grants: &[SessionGrant],
) -> Result<FileApprovalScope, FileGrantOfferError> {
    let tree = DirectoryTreePattern::for_directory(workspace.unwrap_or_else(|| Path::new("")));
    if tree.literal_root().is_none() {
        return Err(FileGrantOfferError::ScopeIsNotOneDirectory);
    }
    let expected = GlobPattern::from(&tree);
    if grants
        .iter()
        .any(|grant| !grant.target_matching.is_pattern() || grant.pattern != expected)
    {
        return Err(FileGrantOfferError::GrantsReachPastTheScope);
    }
    Ok(FileApprovalScope::WorkspaceFiles)
}

/// The reach for a mutation outside it, which is one named directory.
fn external_scope(grants: &[SessionGrant]) -> Result<FileApprovalScope, FileGrantOfferError> {
    let mut roots = grants.iter().map(|grant| {
        if !grant.target_matching.is_pattern() {
            return Err(FileGrantOfferError::ScopeIsNotOneDirectory);
        }
        literal_root(&grant.pattern)
    });
    let first = roots.next().expect("the caller refused an empty offer")?;
    for root in roots {
        if root? != first {
            return Err(FileGrantOfferError::GrantsReachPastTheScope);
        }
    }
    let tail =
        PathTail::encode(first.as_os_str().as_encoded_bytes(), MAX_EXTERNAL_SCOPE_TAIL_BYTES).map_err(|error| {
            match error {
                PathTailError::NoBasename => FileGrantOfferError::ScopeHasNoName,
                PathTailError::BasenameTooLong { .. } => FileGrantOfferError::ScopeNameTooLong,
            }
        })?;
    Ok(FileApprovalScope::ExternalTree(tail.into_string()))
}

/// The one directory a pattern names, or the refusal to guess at one.
fn literal_root(pattern: &GlobPattern) -> Result<PathBuf, FileGrantOfferError> {
    DirectoryTreePattern::parse(pattern)
        .and_then(|tree| tree.literal_root().map(Path::to_path_buf))
        .ok_or(FileGrantOfferError::ScopeIsNotOneDirectory)
}

#[cfg(test)]
mod tests;
