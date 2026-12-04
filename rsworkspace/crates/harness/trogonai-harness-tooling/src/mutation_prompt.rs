//! Putting a change to a file to a person, and what their answer lets it do.
//!
//! [`crate::mutation_outcome`] settles everything that can be settled without
//! asking, and ends a change nobody can be asked about as the refusal that names
//! what would unblock it. This is the rung above: given somewhere to ask, the
//! same change becomes a question, and the answer becomes what the change may
//! do.
//!
//! The question is a view onto the authorization, never a copy of it. The
//! authorization put to the person is the one that comes back admitted, so an
//! allow cannot end up covering a different write than the one shown.

use trogonai_harness_contracts::DenialReason;
use trogonai_harness_permissions::prompt::{PromptAnswer, PromptResponse};
use trogonai_harness_permissions::prompter::{PromptFailed, Prompter};
use trogonai_harness_permissions::request::{FileApprovalRequest, PermissionRequest, RequestError};
use trogonai_harness_text::MAX_ENCODED_LABEL_BYTES;
use trogonai_harness_types::ToolCall;

use crate::command_admission::{HumanApprovalProvenance, PermissionOutcome, ToolExecutionAuthority};
use crate::mutation::FileExecutionAuthorization;
use crate::mutation_outcome::{FileMutationVerdict, file_mutation_outcome};

mod constants;
pub use constants::FILE_MUTATION_LABEL;

/// The label a person reads for a change: the tool and the file it changes.
///
/// A surface that has only the label to show, such as a protocol client or the
/// parent of a subagent, would otherwise show the same word for every change.
/// A path long enough to push the label past what a prompt carries falls back
/// to the shared label rather than making the change unaskable; the path is
/// still in the request itself.
fn file_mutation_label(tool: &str, path: &str) -> String {
    let label = format!("{tool} {path}");
    if label.len() > MAX_ENCODED_LABEL_BYTES {
        return FILE_MUTATION_LABEL.to_owned();
    }
    label
}

/// Why a change cannot be put to a person.
///
/// Each is named for what is actually missing.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UnaskableMutationError {
    /// The change has not been read off the filesystem, so there is nothing to
    /// show.
    #[error("the change has not been prepared, so there is nothing to show")]
    NotPrepared,
    /// No single approval describes what the change would reach, so there is
    /// nothing to offer to remember.
    #[error("no single approval describes what the change would reach")]
    NoGrantOffer,
    /// Admission never said whether the answer permits the change or only
    /// permits saying it is unnecessary.
    #[error("the change does not say what an approval of it would permit")]
    NoApprovalIntent,
    /// The question itself is more than one prompt can carry.
    #[error(transparent)]
    Request(#[from] RequestError),
}

/// The name [`UnaskableMutationError`] had before every error type ended in `Error`.
pub type UnaskableMutation = UnaskableMutationError;

/// Why asking about a change produced no outcome.
///
/// A transport that cannot show anything right now is not one of these: the
/// reference turns that into the same refusal it produces when there is no
/// transport at all, and so does [`file_mutation_outcome_asking`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MutationPromptError {
    /// The change was never one a person could be shown.
    #[error(transparent)]
    Unaskable(#[from] UnaskableMutationError),
    /// The transport broke while asking.
    #[error("the prompt was not answered: {0}")]
    Broken(String),
}

/// The name [`MutationPromptError`] had before every error type ended in `Error`.
pub type MutationPromptFailed = MutationPromptError;

/// The question a person is asked about a change to a file.
///
/// # Errors
///
/// Returns [`UnaskableMutationError`] naming what admission did not produce, or the
/// request error when the change is more than one prompt can show.
pub fn file_mutation_permission_request(
    id: u64,
    label: &str,
    authorization: &FileExecutionAuthorization<'_>,
) -> Result<PermissionRequest, UnaskableMutationError> {
    let preview = authorization.preview().ok_or(UnaskableMutationError::NotPrepared)?;
    let intent = authorization
        .approval_intent()
        .ok_or(UnaskableMutationError::NoApprovalIntent)?;
    let offer = authorization
        .grant_offer()
        .ok_or(UnaskableMutationError::NoGrantOffer)?;
    Ok(
        PermissionRequest::new(id, label)?.about_a_file(FileApprovalRequest::new(
            authorization.input().operation(),
            intent,
            preview.clone(),
            offer.scope().clone(),
        ))?,
    )
}

/// What a change becomes once a person has answered about it.
#[must_use]
pub fn file_mutation_outcome_for_response<'c>(
    authorization: FileExecutionAuthorization<'c>,
    response: PromptResponse,
) -> PermissionOutcome<'c> {
    let outcome = match response.answer() {
        PromptAnswer::Deny => PermissionOutcome::refused(DenialReason::UserDenied),
        PromptAnswer::Once => admitted(authorization, HumanApprovalProvenance::Once),
        PromptAnswer::Always => admitted(authorization, HumanApprovalProvenance::Always),
    };
    outcome.with_feedback(response.into_feedback())
}

/// The change, admitted on the authority a person gave it.
fn admitted<'c>(
    authorization: FileExecutionAuthorization<'c>,
    human_approval: HumanApprovalProvenance,
) -> PermissionOutcome<'c> {
    PermissionOutcome::Admitted {
        authority: ToolExecutionAuthority::FileMutation(Box::new(authorization)),
        human_approval,
        feedback: None,
        auto_review: None,
    }
}

/// What a change may do, asking whoever can be asked.
///
/// With no transport, or with one that cannot show anything at the moment, this
/// is exactly [`file_mutation_outcome`]: the refusal that names whether a
/// configured rule or a plain approval is what the change is waiting on.
///
/// # Errors
///
/// Returns [`MutationPromptError`] when the change was never one a person could
/// be shown, or when the transport broke partway through asking.
pub async fn file_mutation_outcome_asking<'c>(
    verdict: FileMutationVerdict<'c>,
    prompter: Option<&dyn Prompter>,
    call: &ToolCall,
    request_id: u64,
) -> Result<PermissionOutcome<'c>, MutationPromptError> {
    let authorization = match verdict {
        FileMutationVerdict::Settled(outcome) => return Ok(outcome),
        FileMutationVerdict::Prompt(authorization) => authorization,
    };
    let Some(prompter) = prompter else {
        return Ok(file_mutation_outcome(FileMutationVerdict::Prompt(authorization)));
    };
    let label = match authorization.preview() {
        Some(preview) => file_mutation_label(call.name.as_str(), preview.path().as_str()),
        None => FILE_MUTATION_LABEL.to_owned(),
    };
    let request = file_mutation_permission_request(request_id, &label, &authorization)?;
    let answered = {
        let review = authorization.prepared().map(|prepared| prepared.review());
        let offered = authorization
            .grant_offer()
            .ok_or(UnaskableMutationError::NoGrantOffer)?;
        prompter.request(request, call, review, offered.grants()).await
    };
    match answered {
        Err(PromptFailed::Unavailable) => Ok(file_mutation_outcome(FileMutationVerdict::Prompt(authorization))),
        Err(PromptFailed::Broken(reason)) => Err(MutationPromptError::Broken(reason)),
        Ok(response) => Ok(file_mutation_outcome_for_response(authorization, response)),
    }
}

#[cfg(test)]
mod tests;
