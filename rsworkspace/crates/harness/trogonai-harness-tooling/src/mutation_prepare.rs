//! Turning an authorized call into a change somebody can be shown.
//!
//! Splitting there is what the borrow needs, and it is also what a caller wants:
//! the first step is where the filesystem can disagree with the proof, and the
//! second cannot fail for any reason a retry would fix.

use trogonai_harness_contracts::mutation::{MutationInput, PolicyEvaluatedFileTargets, TraversalScope};
use trogonai_harness_host::DirectoryTree;
use trogonai_harness_permissions::FileTargetPreparer;
use trogonai_harness_text::{MAX_ENCODED_PATH_BYTES, PathTail};
use trogonai_harness_workspace::WorkspaceRoot;

use crate::mutation::{MutationBinding, MutationPrepareError, PreparedFileMutation, SemanticError};
use crate::mutation_change::MutationChange;
use crate::mutation_preimage::read_approved_preimage;

mod constants;
use constants::PREVIEW_TOO_LARGE;
pub use constants::TARGET_MISMATCH;

/// Why an approved target was not accepted as still describing the call.
///
/// The two arms are not the same news. A mismatch is an answer about the
/// workspace and the model is told it in [`TARGET_MISMATCH`]; a host that could
/// not answer at all compared nothing, and saying the target moved would be
/// inventing a finding out of a failure to look.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TargetNoLongerApprovedError {
    /// The call resolves somewhere other than the proof it carries.
    #[error("{}", TARGET_MISMATCH)]
    Mismatch,
    /// The host could not say where the call leads.
    #[error("the workspace could not be read")]
    Unavailable,
}

/// The name [`TargetNoLongerApprovedError`] had before every error type ended in `Error`.
pub type TargetNoLongerApproved = TargetNoLongerApprovedError;

/// Checks that the target a call was approved for is still the one it reaches.
///
/// # Errors
///
/// Returns [`TargetNoLongerApprovedError::Mismatch`] when the call leads elsewhere,
/// including when it no longer resolves at all, and
/// [`TargetNoLongerApprovedError::Unavailable`] when the host could not answer.
pub async fn approved_target_still_matches(
    preparer: &FileTargetPreparer,
    root: &WorkspaceRoot,
    input: &MutationInput,
    targets: &PolicyEvaluatedFileTargets,
) -> Result<(), TargetNoLongerApprovedError> {
    match preparer.proof_matches(root, input, targets).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(TargetNoLongerApprovedError::Mismatch),
        Err(_) => Err(TargetNoLongerApprovedError::Unavailable),
    }
}

/// Reads the approved file and works out what the call would leave in it.
///
/// # Errors
///
/// Returns [`MutationPrepareError::Refused`] with the sentence the model is told, and
/// [`MutationPrepareError::Host`] when the filesystem could not answer.
pub async fn approved_change(
    tree: &dyn DirectoryTree,
    input: &MutationInput,
    targets: &PolicyEvaluatedFileTargets,
) -> Result<MutationChange, MutationPrepareError> {
    let preimage = read_approved_preimage(tree, input, targets).await?;
    Ok(MutationChange::derive(input, preimage)?)
}

/// Renders a change into the mutation a prompt shows and an apply commits.
///
/// # Errors
///
/// Returns [`SemanticError`] when the path cannot be shown safely or the
/// change does not fit what a request may carry.
pub fn prepared_mutation<'c>(
    change: &'c MutationChange,
    binding: MutationBinding,
    input: &MutationInput,
    targets: PolicyEvaluatedFileTargets,
) -> Result<PreparedFileMutation<'c>, SemanticError> {
    let operation = input.operation();
    let display_path = display_path(input, &targets)?;
    let content = change.prepared_content(&display_path)?;
    Ok(PreparedFileMutation::new(binding, operation, targets, content))
}

/// The path the approval prompt names.
///
/// An external anchor shows the resolved path, because the path the call asked
/// for was reached through a link out of the workspace and showing it would read
/// as a local file. A workspace anchor shows what was asked for, which is what
/// the person reading the prompt is thinking in.
fn display_path(input: &MutationInput, targets: &PolicyEvaluatedFileTargets) -> Result<PathTail, SemanticError> {
    let path = match targets.anchor().scope {
        TraversalScope::External => targets.canonical_target_path(),
        TraversalScope::Workspace => input.path(),
    };
    PathTail::encode(path.as_bytes(), MAX_ENCODED_PATH_BYTES).map_err(|_| SemanticError::new(PREVIEW_TOO_LARGE))
}
