//! What a person confirming an answer about one call is remembering, and shown.
//!
//! A confirmed answer outlives the call it was given about, so it needs two
//! things the call itself does not carry: the exact bytes a later call has to
//! agree on for the same answer to cover it, and a line a person reviewing
//! their own answers can read. [`crate::permission_identity`] writes both once
//! the subject is known. This is the rung that works out what the subject is.
//!
//! There are two subjects and they are reached differently. A change to a file
//! is keyed by the change, which means the file has to be read and the write
//! has to survive the rules before anything can be keyed at all: an answer
//! remembered for a change a rule already refuses is an answer nobody was ever
//! going to be asked for. Everything else is keyed by what the call would do,
//! which is the settled command for a command and the paths for anything else,
//! and is shown under the same label the person would have been asked under.
//!
//! The change is admitted in ask mode with somebody to ask and with nothing
//! granted, because this is not a decision: it is the preparation a decision
//! would have started from, and reading a session's own answers back into it
//! would key a change under an answer that was given about a different one.

use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_contracts::mutation::is_mutation_tool;
use trogonai_harness_host::DirectoryTree;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::rule::PermissionRuleSet;
use trogonai_harness_permissions::{DisplayIdentity, IdentityError, RuleKey};
use trogonai_harness_types::ToolCall;
use trogonai_harness_workspace::WorkspaceRoot;

use crate::call_target::{CallJudgement, CallTargetError};
use crate::mutation_admission::{
    FileMutationAdmission, FileMutationPreflight, FileMutationRequest, admit_file_mutation,
};
use crate::mutation_call::prepare_file_mutation_call;
use crate::mutation_prepare::approved_change;
use crate::permission_identity::{
    CallIdentityError, CallSubject, call_rule_key, file_mutation_display_identity, file_mutation_rule_key,
};
use crate::permission_prompt::{UnaskableCallError, interactive_permission_request};
use crate::run_command::{RunCommandError, run_command_context};

mod constants;
use constants::UNASKED_REQUEST_ID;

/// Where a change to a file is prepared, read and judged.
///
/// They are one value here because a caller that mixed a workspace from one place with a
/// filesystem from another would key an answer against a file it never read.
pub struct MutationSubject<'a> {
    /// The workspace the change is judged inside.
    pub root: &'a WorkspaceRoot,
    /// The rules the user has written down.
    pub rules: &'a PermissionRuleSet,
    /// How a path argument becomes the entry a write lands on.
    pub preparer: &'a FileTargetPreparer,
    /// The filesystem the file is read from.
    pub tree: &'a dyn DirectoryTree,
}

/// What a confirmed answer about one call is stored under and shown as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionStateAction {
    /// The bytes a later call has to agree on for this answer to cover it.
    pub key: RuleKey,
    /// The line a person reviewing their own answers reads.
    pub display_identity: DisplayIdentity,
}

/// Why a call could not be turned into an answer anybody could confirm.
#[derive(Debug, thiserror::Error)]
pub enum PermissionStateError {
    /// The call is a change to a file and could not be prepared into one.
    #[error("the call could not be prepared into a change an answer covers")]
    Preparation,
    /// A rule already refuses the change, so there is no answer to remember.
    #[error("a rule already refuses this change")]
    Denied,
    /// The call was never one a person could be shown, so it has no label.
    #[error(transparent)]
    Unaskable(#[from] UnaskableCallError),
    /// What the call would reach could not be worked out.
    #[error(transparent)]
    Target(#[from] CallTargetError),
    /// The call could not be keyed.
    #[error(transparent)]
    Identity(#[from] CallIdentityError),
    /// What a person would be shown does not fit what a rule may be shown as.
    #[error(transparent)]
    Display(#[from] IdentityError),
}

/// Works out what an answer about this call would be remembered under.
///
/// # Errors
///
/// Returns [`PermissionStateError::Denied`] when a rule already refuses the
/// change, and one of the other arms when the call could not be prepared,
/// judged, keyed or shown.
pub async fn prepare_permission_state_action(
    judgement: &CallJudgement<'_>,
    subject: &MutationSubject<'_>,
    call: &ToolCall,
    arguments: &serde_json::Value,
) -> Result<PermissionStateAction, PermissionStateError> {
    if !is_mutation_tool(call.name.as_str()) {
        return call_action(judgement, call, arguments).await;
    }
    mutation_action(judgement, subject, call).await
}

/// The answer a call that is not a change to a file is remembered under.
async fn call_action(
    judgement: &CallJudgement<'_>,
    call: &ToolCall,
    arguments: &serde_json::Value,
) -> Result<PermissionStateAction, PermissionStateError> {
    let request = interactive_permission_request(judgement, call, arguments, UNASKED_REQUEST_ID, None).await?;
    let display_identity = DisplayIdentity::new(request.label().as_bytes().to_vec())?;
    let settled = run_command_context(judgement.registry, &call.name, arguments, judgement.command).await;
    let key = match settled {
        Ok(context) => call_rule_key(call, CallSubject::Command(&context))?,
        Err(RunCommandError::NotRunCommand) => {
            let targets = judgement.targets(&call.name, arguments).await?;
            call_rule_key(call, CallSubject::Structured(&targets))?
        }
        Err(other) => return Err(CallTargetError::Command(other).into()),
    };
    Ok(PermissionStateAction { key, display_identity })
}

/// The answer a change to a file is remembered under.
async fn mutation_action(
    judgement: &CallJudgement<'_>,
    subject: &MutationSubject<'_>,
    call: &ToolCall,
) -> Result<PermissionStateAction, PermissionStateError> {
    let nothing_granted = SessionGrants::default();
    let request = FileMutationRequest {
        root: subject.root,
        mode: PermissionMode::Ask,
        rules: subject.rules,
        session_grants: &nothing_granted,
        local_grants: &nothing_granted,
        can_prompt: true,
        session_state: None,
        prepare_permission_identity: true,
    };
    let prepared_call = prepare_file_mutation_call(judgement.registry, subject.preparer, subject.root, call)
        .await
        .map_err(|_| PermissionStateError::Preparation)?;
    let admission =
        admit_file_mutation(call, prepared_call, &request).map_err(|_| PermissionStateError::Preparation)?;

    let read_change;
    let preflight = match admission {
        FileMutationAdmission::Decided(preflight) => preflight,
        FileMutationAdmission::Pending(pending) => {
            read_change = approved_change(subject.tree, pending.input(), pending.policy_targets())
                .await
                .map_err(|_| PermissionStateError::Preparation)?;
            pending
                .settle(&read_change, &request)
                .map_err(|_| PermissionStateError::Preparation)?
        }
    };

    let authorization = match preflight {
        FileMutationPreflight::Allowed(authorization)
        | FileMutationPreflight::Prompt(authorization)
        | FileMutationPreflight::PermissionRequired(authorization) => authorization,
        FileMutationPreflight::Denied(_) => return Err(PermissionStateError::Denied),
    };
    let prepared = authorization.prepared().ok_or(PermissionStateError::Preparation)?;
    Ok(PermissionStateAction {
        key: file_mutation_rule_key(prepared)?,
        display_identity: file_mutation_display_identity(prepared)?,
    })
}
