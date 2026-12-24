//! Putting a call to a person, and what their answer lets it do.
//!
//! [`crate::resolved_admission`] settles everything that can be settled without
//! asking, and ends a call nobody can be asked about as the refusal naming what
//! would unblock it. This is the rung above: given somewhere to ask, that
//! refusal becomes a question, and the answer becomes what the call may do.

use trogonai_harness_contracts::DenialReason;
use trogonai_harness_permissions::classification::{Action, CommandAction};
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::prompt::{PromptAnswer, PromptResponse};
use trogonai_harness_permissions::prompter::{PromptFailed, Prompter};
use trogonai_harness_permissions::request::{MAX_TOOL_ARGUMENTS_PREVIEW_BYTES, PermissionRequest, RequestError};
use trogonai_harness_text::TerminalSafe;
use trogonai_harness_types::ToolCall;

use crate::call_target::{CallJudgement, CallTargetError};
use crate::command_admission::{
    PermissionOutcome, PermissionRequirement, ShellAuthorizationSource, ToolExecutionAuthority,
};
use crate::compatibility::AmbiguousCompatibilityError;
use crate::exact_approval::exact_approval_grants;
use crate::label::run_command_permission_label;
use crate::permission_outcome::outcome_for_response;
use crate::proven_bindings::proven_bindings_for_action;
use crate::run_command::{RunCommandError, run_command_context};

/// Why a call could not be turned into a question at all.
#[derive(Debug, thiserror::Error)]
pub enum UnaskableCallError {
    /// The call runs a command, and the command could not be settled into the
    /// one request an answer would be given for.
    #[error(transparent)]
    Command(#[from] RunCommandError),
    /// Two tools claim the command, so there is no single name to ask under.
    #[error(transparent)]
    Ambiguous(#[from] AmbiguousCompatibilityError),
    /// The question itself is more than one prompt can carry.
    #[error(transparent)]
    Request(#[from] RequestError),
}

/// The name [`UnaskableCallError`] had before every error type ended in `Error`.
pub type UnaskableCall = UnaskableCallError;

/// Why asking about a call produced no outcome.
///
/// A transport that cannot show anything right now is not one of these: the
/// reference turns that into the same refusal it produces when there is no
/// transport at all, and so do the asking rungs here.
#[derive(Debug, thiserror::Error)]
pub enum CallPromptError {
    /// The call was never one a person could be shown.
    #[error(transparent)]
    Unaskable(#[from] UnaskableCallError),
    /// What a remembered answer would stand for could not be worked out, which
    /// is the same failure judging the call the first time would have produced.
    #[error(transparent)]
    Target(#[from] CallTargetError),
    /// The transport broke while asking.
    #[error("the prompt was not answered: {0}")]
    Broken(String),
}

/// The name [`CallPromptError`] had before every error type ended in `Error`.
pub type CallPromptFailed = CallPromptError;

/// The question a person is asked about one call.
///
/// A call that runs a command is asked about as the command, under its own
/// label and beside the command line as it would be pasted, together with
/// what the repository's git config would make it run, which the command
/// line does not show. Every other call is
/// asked about under the label the registry composes for it, and one that
/// reached the runtime over a protocol also shows a projection of its arguments, because
/// nothing built in vouches for what that tool does with them.
///
/// `label_override` is the line the vision path supplies for a call whose real subject is the
/// files it would read rather than the call itself.
///
/// # Errors
///
/// Returns [`UnaskableCallError`] when the command cannot be settled, when two tools
/// claim it, or when the question is larger than one prompt can carry.
pub async fn interactive_permission_request(
    judgement: &CallJudgement<'_>,
    call: &ToolCall,
    arguments: &serde_json::Value,
    id: u64,
    label_override: Option<&str>,
) -> Result<PermissionRequest, UnaskableCallError> {
    let settled = run_command_context(judgement.registry, &call.name, arguments, judgement.command).await;
    match settled {
        Ok(context) => {
            if let Some(label) = label_override {
                return Ok(PermissionRequest::new(id, label)?);
            }
            let label = run_command_permission_label(&context.command);
            let action = Action::Command(CommandAction {
                command: &context.command,
                resolved_cwd: &context.resolved_cwd,
                background: context.background,
                target_os: context.target_os,
            });
            let bindings = proven_bindings_for_action(&action, judgement.context.host.files()).await;
            Ok(PermissionRequest::new(id, label)?
                .about_a_command(context.environment.approval_command(&context.command))
                .showing_repository_git_programs(
                    bindings.repository_git_programs,
                    bindings.repository_git_programs_incomplete,
                ))
        }
        Err(RunCommandError::NotRunCommand) => {
            let label = match label_override {
                Some(label) => label.to_owned(),
                None => judgement.registry.permission_label(call)?,
            };
            let request = PermissionRequest::new(id, label)?;
            if judgement.registry.get(&call.name).is_none() && judgement.dynamic.is_available(&call.name).await {
                let preview = TerminalSafe::encode(call.arguments_json.as_bytes(), MAX_TOOL_ARGUMENTS_PREVIEW_BYTES);
                return Ok(request.showing_arguments(preview.into_string())?);
            }
            Ok(request)
        }
        Err(other) => Err(UnaskableCallError::Command(other)),
    }
}

/// What a call becomes once there is somebody to ask about it.
///
/// With no transport, or with one that cannot show anything at the moment,
/// `settled` is the answer: the refusal that names whether a configured rule or
/// a plain approval is what the call is waiting on.
///
/// The reviewer's verdict rides through the question unchanged. It explains why
/// the person is being asked rather than being part of what they answer, so an
/// outcome built from their answer carries the same one the refusal did.
///
/// # Errors
///
/// Returns [`CallPromptError`] when the call was never one a person could be
/// shown, when what a remembered answer would stand for cannot be worked out, or
/// when the transport broke partway through asking.
pub async fn permission_outcome_asking<'mutation>(
    settled: PermissionOutcome<'mutation>,
    judgement: &CallJudgement<'_>,
    prompter: Option<&dyn Prompter>,
    call: &ToolCall,
    arguments: &serde_json::Value,
    id: u64,
    label_override: Option<&str>,
) -> Result<PermissionOutcome<'mutation>, CallPromptError> {
    if !asks_a_person(&settled) {
        return Ok(settled);
    }
    let Some(prompter) = prompter else {
        return Ok(settled);
    };
    let read_authority = match judgement.registry.get(&call.name) {
        Some(tool) => match tool.search_read_root(arguments) {
            Some(root) => Some(
                // Bound to the call being asked about, not to the context it is
                // judged under, which a front end shares across a whole turn.
                crate::read_access::ReadExecutionAuthority::capture_for_call(
                    tool.spec(),
                    root,
                    arguments,
                    judgement.context,
                    &call.id,
                )
                .await
                .map_err(|error| CallPromptError::Broken(error.to_string()))?,
            ),
            None => None,
        },
        None => None,
    };
    let auto_review = settled.auto_review().cloned();
    let request = interactive_permission_request(judgement, call, arguments, id, label_override)
        .await
        .map_err(CallPromptError::Unaskable)?;
    let offer = match &read_authority {
        Some(read) => {
            exact_approval_grants(
                judgement,
                call,
                arguments,
                &SessionGrants::new(),
                &ToolExecutionAuthority::ScopedRead(read.clone()),
            )
            .await?
        }
        None => grant_offer(judgement, call, arguments).await?,
    };
    match prompter.request(request, call, None, offer.grants()).await {
        Err(PromptFailed::Unavailable) => Ok(settled),
        Err(PromptFailed::Broken(reason)) => Err(CallPromptError::Broken(reason)),
        Ok(response) => {
            let source = interactive_source(&response);
            let outcome = outcome_for_response(
                judgement.registry,
                &call.name,
                arguments,
                judgement.command,
                response,
                source,
            )
            .await;
            let outcome = match (outcome, read_authority) {
                (
                    PermissionOutcome::Admitted {
                        authority: ToolExecutionAuthority::Ordinary,
                        human_approval,
                        feedback,
                        auto_review,
                    },
                    Some(read),
                ) => PermissionOutcome::Admitted {
                    authority: ToolExecutionAuthority::ScopedRead(read),
                    human_approval,
                    feedback,
                    auto_review,
                },
                (outcome, _) => outcome,
            };
            Ok(outcome.with_auto_review(auto_review))
        }
    }
}

/// Whether this outcome is one a person was going to be asked about.
#[must_use]
pub fn asks_a_person(settled: &PermissionOutcome<'_>) -> bool {
    matches!(
        settled,
        PermissionOutcome::Refused {
            denial: DenialReason::PermissionRequired,
            requirement: Some(PermissionRequirement::ConfiguredRule | PermissionRequirement::ApprovalRequired),
            ..
        }
    )
}

/// What a remembered answer to this question would stand for.
///
/// An exact permission/target offer is derived before the wait. Durable child
/// approval records must carry the same identity the next call checks.
async fn grant_offer(
    judgement: &CallJudgement<'_>,
    call: &ToolCall,
    arguments: &serde_json::Value,
) -> Result<SessionGrants, CallTargetError> {
    exact_approval_grants(
        judgement,
        call,
        arguments,
        &SessionGrants::new(),
        &ToolExecutionAuthority::Ordinary,
    )
    .await
}

/// How durably the person answered.
fn interactive_source(response: &PromptResponse) -> ShellAuthorizationSource {
    if response.answer() == PromptAnswer::Always {
        ShellAuthorizationSource::InteractiveAlways
    } else {
        ShellAuthorizationSource::InteractiveOnce
    }
}
