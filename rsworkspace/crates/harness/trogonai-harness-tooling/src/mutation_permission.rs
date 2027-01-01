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
use trogonai_harness_contracts::mutation::{FileApprovalIntent, MutationInput, PolicyEvaluatedFileTargets};
use trogonai_harness_host::DirectoryTree;
use trogonai_harness_permissions::classification::ReviewTurnContext;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_types::ToolCall;

use crate::command_admission::{HumanApprovalProvenance, PermissionOutcome, ToolExecutionAuthority};
use crate::exact_approval::exact_file_mutation_grants;
use crate::mutation::{
    AuthorizedChange, FileExecutionAuthorization, MutationBinding, MutationPrepareError, SemanticError,
};
use crate::mutation_admission::{
    FileMutationAdmission, FileMutationPreflight, FileMutationRequest, admit_file_mutation,
};
use crate::mutation_call::PreparedFileMutationCall;
use crate::mutation_change::MutationChange;
use crate::mutation_outcome::{FileMutationVerdict, prepared_file_mutation_outcome};
use crate::mutation_prepare::{approved_change, prepared_mutation};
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
    /// The prompt cannot honestly describe the scope of the grant.
    #[error(transparent)]
    Grant(#[from] trogonai_harness_permissions::FileGrantOfferError),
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
    let preflight = match (preflight, held.0.get(), answered) {
        (FileMutationPreflight::Allowed(authorization), Some(change), Some(_)) if authorization.change().is_none() => {
            let binding = MutationBinding::new(call.id.as_str(), &call.arguments_json);
            let targets = authorization.policy_targets().clone();
            match prepared_mutation(change, binding, authorization.input(), targets) {
                Ok(prepared) => FileMutationPreflight::Allowed(authorization.with_prepared(prepared)),
                Err(refusal) => return Ok(refused(&refusal)),
            }
        }
        (preflight, _, _) => preflight,
    };
    let outcome = match prompt {
        None => prepared_file_mutation_outcome(preflight, &reread, call, review_turn).await,
        Some((prompter, id)) => {
            let verdict = crate::mutation_outcome::settle_file_mutation(preflight, &reread, call, review_turn).await;
            crate::mutation_prompt::file_mutation_outcome_asking(verdict, Some(prompter), call, id).await?
        }
    };
    Ok(match answered {
        Some(answer) => stamped(outcome, answer),
        None => outcome,
    })
}

/// Asks about an admitted mutation without granting a different write or rereading a staged change.
///
/// # Errors
/// Returns a preparation or prompting failure without granting the call.
pub async fn escalate_file_mutation<'c>(
    admission: &ResolvedAdmission<'_>,
    call: &ToolCall,
    mut authorization: FileExecutionAuthorization<'c>,
    held: &'c HeldChange,
    prompter: &dyn trogonai_harness_permissions::Prompter,
    request_id: u64,
) -> Result<PermissionOutcome<'c>, PreparedMutationError> {
    let noop = match authorization.change() {
        Some(AuthorizedChange::Retained(retained)) => retained.0.before_hash() == Some(retained.0.after_hash()),
        Some(AuthorizedChange::Prepared(prepared)) => prepared.is_noop(),
        None => {
            let tree = admission
                .judgement
                .context
                .host
                .directories()
                .ok_or(PreparedMutationError::NoDirectories)?;
            let targets = authorization.policy_targets();
            let change = match held.of(tree, authorization.input(), targets).await {
                Ok(change) => change,
                Err(MutationPrepareError::Refused(refusal)) => return Ok(refused(&refusal)),
                Err(MutationPrepareError::Host(error)) => return Err(error.into()),
            };
            let binding = MutationBinding::new(call.id.as_str(), &call.arguments_json);
            let prepared = match prepared_mutation(change, binding, authorization.input(), targets.clone()) {
                Ok(prepared) => prepared,
                Err(refusal) => return Ok(refused(&refusal)),
            };
            let noop = prepared.is_noop();
            authorization = authorization.with_prepared(prepared);
            noop
        }
    };
    let offer = trogonai_harness_permissions::structured_file_grant_offer(
        Some(admission.judgement.command.workspace_root.as_path()),
        authorization.policy_targets(),
    )?;
    let intent = if noop {
        FileApprovalIntent::EqualityDisclosure
    } else {
        FileApprovalIntent::Mutation
    };
    let prompt = FileMutationVerdict::Prompt(authorization.with_approval_intent(intent).with_grant_offer(offer));
    Ok(crate::mutation_prompt::file_mutation_outcome_asking(prompt, Some(prompter), call, request_id).await?)
}

/// What the model is told about a change that cannot describe itself.
fn refused<'c>(failure: &SemanticError) -> PermissionOutcome<'c> {
    PermissionOutcome::tool_failure(failure.message())
}

fn stamped<'c>(outcome: PermissionOutcome<'c>, answer: &AnsweredChange<'_>) -> PermissionOutcome<'c> {
    if answer.human_approval == HumanApprovalProvenance::None {
        return outcome;
    }
    let ToolExecutionAuthority::FileMutation(previous) = answer.authority else {
        return outcome;
    };
    let PermissionOutcome::Admitted {
        authority: ToolExecutionAuthority::FileMutation(current),
        human_approval: HumanApprovalProvenance::None,
        feedback,
        auto_review,
    } = outcome
    else {
        return outcome;
    };
    let same_change = match (previous.change(), current.change()) {
        (Some(AuthorizedChange::Retained(left)), Some(AuthorizedChange::Retained(right))) => left == right,
        (Some(AuthorizedChange::Prepared(left)), Some(AuthorizedChange::Prepared(right))) => {
            left.binding() == right.binding()
                && left.operation() == right.operation()
                && left.target_path() == right.target_path()
                && left.policy_targets().anchor() == right.policy_targets().anchor()
                && left.policy_targets().traversal_directories() == right.policy_targets().traversal_directories()
                && left
                    .policy_targets()
                    .items()
                    .iter()
                    .map(|item| item.expected_identity)
                    .eq(right.policy_targets().items().iter().map(|item| item.expected_identity))
                && left.preimage() == right.preimage()
                && left.after_content() == right.after_content()
        }
        _ => false,
    };
    if !same_change {
        return PermissionOutcome::tool_failure(crate::mutation_prepare::TARGET_MISMATCH);
    }
    let mut authorization = *current;
    if let Some(offer) = previous.grant_offer() {
        authorization = authorization.with_grant_offer(offer.clone());
    }
    if let Some(intent) = previous.approval_intent() {
        authorization = authorization.with_approval_intent(intent);
    }
    PermissionOutcome::Admitted {
        authority: ToolExecutionAuthority::FileMutation(Box::new(authorization)),
        human_approval: answer.human_approval,
        feedback,
        auto_review,
    }
}
