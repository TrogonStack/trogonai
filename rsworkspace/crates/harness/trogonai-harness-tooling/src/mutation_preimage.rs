//! Proving the approved file is still the approved file, and reading it.
//!
//! Nothing here decides anything: a mismatch is a sentence the model is told,
//! and a host that cannot answer at all is the host's failure rather than the
//! call's.

use trogonai_harness_contracts::mutation::{
    MutationInput, MutationOperation, PolicyEvaluatedFileTargets, Preimage, TraversalState,
};
use trogonai_harness_host::{Child, Directory, DirectoryTree, FsError};
use trogonai_harness_types::{ContentHash, FileKind};

use crate::mutation::{MutationPrepareError, SemanticError};
use crate::mutation_change::{IDENTITY_CHANGED, MAX_CONTENT_BYTES};

mod constants;
pub use constants::UNREADABLE_PREIMAGE;
use constants::{NOT_A_REGULAR_FILE, PREIMAGE_TOO_LARGE};

/// Walks the proof again and reads the file it was approved against.
///
/// The identity of the target is checked on both sides of the read, because the
/// reference holds the file open across it and this walk cannot: a name that is
/// re-pointed between the check and the read would otherwise return the wrong
/// file's bytes as the approved preimage.
///
/// # Errors
///
/// Returns [`MutationPrepareError::Refused`] when anything on the path is no longer
/// what it was when the call was authorized, when the target is not a regular
/// file, or when it is past the 16 MiB preparation limit, and
/// [`MutationPrepareError::Host`] when the filesystem could not answer.
pub async fn read_approved_preimage(
    tree: &dyn DirectoryTree,
    input: &MutationInput,
    targets: &PolicyEvaluatedFileTargets,
) -> Result<Preimage<String>, MutationPrepareError> {
    let mut dir = open_anchor(tree, targets.anchor_path()).await?;
    let anchor_identity = dir.identity().await.map_err(unreachable_path)?;
    if anchor_identity != targets.anchor().identity {
        return Err(refused(IDENTITY_CHANGED));
    }

    let mut missing_parent_seen = false;
    for entry in targets.traversal_directories() {
        let component = targets.component(targets.anchor().relative_components[entry.component_index]);
        match entry.state {
            TraversalState::Existing(expected) => {
                if missing_parent_seen {
                    return Err(refused(IDENTITY_CHANGED));
                }
                let next = match dir.open_child(component).await.map_err(unreachable_path)? {
                    Child::Directory(next) => next,
                    Child::SymLink => return Err(refused(IDENTITY_CHANGED)),
                };
                if next.identity().await.map_err(unreachable_path)? != expected {
                    return Err(refused(IDENTITY_CHANGED));
                }
                dir = next;
            }
            TraversalState::Create { .. } => {
                if missing_parent_seen {
                    continue;
                }
                match dir.child_identity(component).await {
                    Err(FsError::NotFound(_)) => missing_parent_seen = true,
                    Ok(_) => return Err(refused(IDENTITY_CHANGED)),
                    Err(error) => return Err(unreachable_path(error)),
                }
            }
        }
    }

    let components = &targets.anchor().relative_components;
    let target_name = targets.component(components[components.len() - 1]);
    let expected_target = targets.items()[0].expected_identity;
    let creates_the_target = expected_target.is_none() && input.operation() == MutationOperation::Write;

    if missing_parent_seen {
        if creates_the_target {
            return Ok(Preimage::Absent);
        }
        return Err(refused(IDENTITY_CHANGED));
    }

    let observed = match dir.child_identity(target_name).await {
        Ok(identity) => identity,
        Err(FsError::NotFound(_)) if creates_the_target => return Ok(Preimage::Absent),
        Err(FsError::NotFound(_)) => return Err(refused(IDENTITY_CHANGED)),
        Err(error) => return Err(unreachable_path(error)),
    };
    let Some(expected) = expected_target else {
        return Err(refused(IDENTITY_CHANGED));
    };
    if observed.kind != FileKind::File || expected.kind != FileKind::File {
        return Err(refused(NOT_A_REGULAR_FILE));
    }
    if observed != expected {
        return Err(refused(IDENTITY_CHANGED));
    }

    let content = read_target(dir.as_ref(), target_name).await?;
    if dir.child_identity(target_name).await.ok() != Some(expected) {
        return Err(refused(IDENTITY_CHANGED));
    }

    Ok(Preimage::Present {
        content_hash: ContentHash::of(content.as_bytes()),
        content,
    })
}

async fn read_target(dir: &dyn Directory, name: &str) -> Result<String, MutationPrepareError> {
    let bytes = dir
        .read_child_prefix(name, MAX_CONTENT_BYTES + 1)
        .await
        .map_err(|error| match error {
            FsError::NotFound(_) | FsError::WrongKind(_) => refused(IDENTITY_CHANGED),
            FsError::AlreadyExists(_)
            | FsError::NotEmpty(_)
            | FsError::OutOfDescriptors(_)
            | FsError::Other { .. }
            | FsError::Unsupported => MutationPrepareError::Host(error),
            FsError::PermissionDenied(_) | FsError::NotUtf8(_) => refused(UNREADABLE_PREIMAGE),
        })?;
    if bytes.len() > MAX_CONTENT_BYTES {
        return Err(refused(PREIMAGE_TOO_LARGE));
    }
    String::from_utf8(bytes).map_err(|_| refused(UNREADABLE_PREIMAGE))
}

/// Re-opens the anchor one component at a time, following no link.
///
/// Descending by handle is the same walk the proof was built by, and a component that has
/// become a link since is the path having changed.
async fn open_anchor(tree: &dyn DirectoryTree, path: &str) -> Result<Box<dyn Directory>, MutationPrepareError> {
    let mut dir = tree.root().await.map_err(unreachable_path)?;
    for name in path.split('/').filter(|name| !name.is_empty()) {
        dir = match dir.open_child(name).await.map_err(unreachable_path)? {
            Child::Directory(next) => next,
            Child::SymLink => return Err(refused(IDENTITY_CHANGED)),
        };
    }
    Ok(dir)
}

/// A path the walk could not follow.
///
/// Everything the host can name about a path is a way of saying the path is no
/// longer what the decision was made about, which is what the model is told.
/// Only the arm the host has no name for is the host's own failure.
fn unreachable_path(error: FsError) -> MutationPrepareError {
    match error {
        FsError::Other { .. } => MutationPrepareError::Host(error),
        _ => refused(IDENTITY_CHANGED),
    }
}

fn refused(message: &str) -> MutationPrepareError {
    MutationPrepareError::Refused(SemanticError::new(message))
}
