//! Admitting a change to a file that has already been prepared.
//!
//! [`crate::resolved_admission`] turns a change to a file away, because
//! admitting one means reading the file in the middle of the decision, and what
//! that read produces has to outlive the decision that borrows it. This is the
//! other half of the seam: the caller that owns the call lends a [`HeldChange`]
//! out of its own frame, the read lands there, and the admitted authority
//! borrows it for as long as the caller holds it.

use std::cell::OnceCell;

use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_contracts::mutation::{MutationInput, PolicyEvaluatedFileTargets};
use trogonai_harness_host::DirectoryTree;
use trogonai_harness_permissions::classification::ReviewTurnContext;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_types::ToolCall;

use crate::command_admission::{HumanApprovalProvenance, PermissionOutcome, ToolExecutionAuthority};
use crate::exact_approval::exact_file_mutation_grants;
use crate::mutation::{MutationPrepareError, SemanticError};
use crate::mutation_admission::{FileMutationAdmission, FileMutationRequest, admit_file_mutation};
use crate::mutation_call::PreparedFileMutationCall;
use crate::mutation_change::MutationChange;
use crate::mutation_outcome::prepared_file_mutation_outcome;
use crate::mutation_prepare::approved_change;
use crate::resolved_admission::ResolvedAdmission;

/// Where the file a change is judged against is read to.
///
/// One slot belongs to one call. The caller declares it beside the call it is
/// deciding about and lends it to the decision, which is what lets an admitted
/// change carry a borrow of the file rather than a copy of it.
#[derive(Debug, Default)]
pub struct HeldChange(OnceCell<MutationChange>);

impl HeldChange {
    /// A slot with nothing read into it yet.
    #[must_use]
    pub const fn new() -> Self {
        Self(OnceCell::new())
    }

    /// The file as this call's decision sees it, read once and kept.
    ///
    /// A call is admitted more than once when the authority in force moves while an answer is
    /// out.
    async fn of(
        &self,
        tree: &dyn DirectoryTree,
        input: &MutationInput,
        targets: &PolicyEvaluatedFileTargets,
    ) -> Result<&MutationChange, MutationPrepareError> {
        if let Some(change) = self.0.get() {
            return Ok(change);
        }
        let change = approved_change(tree, input, targets).await?;
        Ok(self.0.get_or_init(|| change))
    }
}

/// What a person already answered about this change.
pub struct AnsweredChange<'a> {
    /// What they were shown, which is what their answer is scoped to.
    pub authority: &'a ToolExecutionAuthority<'a>,
    /// What they gave.
    pub human_approval: HumanApprovalProvenance,
}

/// Why a prepared change could not be judged at all.
#[derive(Debug, thiserror::Error)]
pub enum PreparedMutationError {
    /// This host offers nothing to read the file with.
    ///
    /// A host built without a directory tree cannot answer what the file holds, and a change is
    /// not something to decide about without knowing that.
    #[error("this host cannot read the file a change would be judged against")]
    NoDirectories,
    /// The permission transport could not settle the retained change.
    #[error(transparent)]
    Prompt(#[from] crate::mutation_prompt::MutationPromptError),
    /// The filesystem could not answer.
    #[error(transparent)]
    Host(#[from] trogonai_harness_host::FsError),
}

/// What a prepared change to a file may do, and who is left to ask.
///
/// `answered` is what a person already said, when this is a re-asking. The
/// reference widens the grants for that one re-reading by exactly what they
/// were shown and stamps their answer back onto the outcome, so a change they
/// allowed does not come back needing them to allow it again.
///
/// # Errors
///
/// Returns [`PreparedMutationError`] when the file could not be read at all.
pub async fn prepared_file_mutation_permission<'c>(
    admission: &ResolvedAdmission<'_>,
    call: &ToolCall,
    prepared: PreparedFileMutationCall,
    held: &'c HeldChange,
    review_turn: Option<ReviewTurnContext<'_>>,
    answered: Option<&AnsweredChange<'_>>,
) -> Result<PermissionOutcome<'c>, PreparedMutationError> {
    prepared_file_mutation_permission_asking(admission, call, prepared, held, review_turn, answered, None).await
}

/// Admits a prepared file change and preserves its typed authority through a prompt.
///
/// # Errors
/// Returns a preparation or prompting failure without granting the call.
pub async fn prepared_file_mutation_permission_asking<'c>(
    admission: &ResolvedAdmission<'_>,
    call: &ToolCall,
    prepared: PreparedFileMutationCall,
    held: &'c HeldChange,
    review_turn: Option<ReviewTurnContext<'_>>,
    answered: Option<&AnsweredChange<'_>>,
    prompt: Option<(&dyn trogonai_harness_permissions::prompter::Prompter, u64)>,
) -> Result<PermissionOutcome<'c>, PreparedMutationError> {
    let retained = prepared.retained().is_some();
    let widened: SessionGrants;
    let grants = match answered {
        Some(answer) if answer.human_approval != HumanApprovalProvenance::None => {
            widened = exact_file_mutation_grants(admission.grants, answer.authority);
            &widened
        }
        _ => admission.grants,
    };
    let reread = ResolvedAdmission { grants, ..*admission };
    let nothing_local = SessionGrants::default();
    let request = FileMutationRequest {
        root: reread.judgement.command.workspace_root,
        mode: reread.mode,
        rules: reread.rules,
        session_grants: reread.grants,
        local_grants: &nothing_local,
        can_prompt: prompt.is_some() || reread.mode == PermissionMode::Auto,
        session_state: reread.state,
        prepare_permission_identity: false,
    };
    let preflight = match admit_file_mutation(call, prepared, &request) {
        Err(refusal) => return Ok(refused(&refusal)),
        Ok(FileMutationAdmission::Decided(preflight)) => preflight,
        Ok(FileMutationAdmission::Pending(pending)) if retained => match pending.settle_retained(&request) {
            Ok(preflight) => preflight,
            Err(refusal) => return Ok(refused(&refusal)),
        },
        Ok(FileMutationAdmission::Pending(pending)) => {
            let Some(tree) = reread.judgement.context.host.directories() else {
                return Err(PreparedMutationError::NoDirectories);
            };
            let change = match held.of(tree, pending.input(), pending.policy_targets()).await {
                Ok(change) => change,
                Err(MutationPrepareError::Refused(refusal)) => return Ok(refused(&refusal)),
                Err(MutationPrepareError::Host(error)) => return Err(error.into()),
            };
            match pending.settle(change, &request) {
                Ok(preflight) => preflight,
                Err(refusal) => return Ok(refused(&refusal)),
            }
        }
    };
    let outcome = match prompt {
        None => prepared_file_mutation_outcome(preflight, &reread, call, review_turn).await,
        Some((prompter, id)) => {
            let verdict = crate::mutation_outcome::settle_file_mutation(preflight, &reread, call, review_turn).await;
            crate::mutation_prompt::file_mutation_outcome_asking(verdict, Some(prompter), call, id).await?
        }
    };
    Ok(match answered {
        Some(answer) => stamped(outcome, answer.human_approval),
        None => outcome,
    })
}

/// What the model is told about a change that cannot describe itself.
fn refused<'c>(failure: &SemanticError) -> PermissionOutcome<'c> {
    PermissionOutcome::tool_failure(failure.message())
}

/// The outcome with the person's own answer recorded on it.
///
/// The same stamping the ordinary re-reading does, for the one authority it
/// never reaches.
fn stamped<'c>(outcome: PermissionOutcome<'c>, answered: HumanApprovalProvenance) -> PermissionOutcome<'c> {
    if answered == HumanApprovalProvenance::None {
        return outcome;
    }
    let PermissionOutcome::Admitted {
        authority,
        feedback,
        auto_review,
        ..
    } = outcome
    else {
        return outcome;
    };
    PermissionOutcome::Admitted {
        authority,
        human_approval: answered,
        feedback,
        auto_review,
    }
}
