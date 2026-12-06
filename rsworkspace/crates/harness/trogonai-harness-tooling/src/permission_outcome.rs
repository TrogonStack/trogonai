//! Turning a settled permission decision into what the call may then do.
//!
//! A command is authorized for exactly the request it was settled as, never for
//! the arguments that named it, which is why the authority carries a
//! fingerprint of the settled context rather than the command line.

use trogonai_harness_contracts::DenialReason;
use trogonai_harness_permissions::prompt::{PromptAnswer, PromptResponse};
use trogonai_harness_types::ToolName;

use crate::command_admission::{
    AdmissionFingerprint, CommandContext, CommandExecutionAuthority, HumanApprovalProvenance, PermissionOutcome,
    ShellAuthorizationSource, ToolExecutionAuthority,
};
use crate::registry::Registry;
use crate::run_command::{CommandHost, run_command_context};

/// A call that may run as itself, with nothing to re-check.
#[must_use]
pub const fn ordinary_outcome<'mutation>(human_approval: HumanApprovalProvenance) -> PermissionOutcome<'mutation> {
    PermissionOutcome::Admitted {
        authority: ToolExecutionAuthority::Ordinary,
        human_approval,
        feedback: None,
        auto_review: None,
    }
}

/// A command that may be carried by a shell, on this authority.
#[must_use]
pub fn shell_outcome<'mutation>(
    context: &CommandContext,
    human_approval: HumanApprovalProvenance,
    source: ShellAuthorizationSource,
) -> PermissionOutcome<'mutation> {
    PermissionOutcome::Admitted {
        authority: ToolExecutionAuthority::RunCommand(CommandExecutionAuthority::ShellAllowed {
            fingerprint: AdmissionFingerprint::new(context),
            source,
        }),
        human_approval,
        feedback: None,
        auto_review: None,
    }
}

/// What an admitted call may do, whichever kind of call it is.
///
/// A command that no longer settles is refused rather than admitted: the
/// authority is only meaningful for a request that can still be built, and a
/// directory that went away between the decision and here is exactly the case
/// the fingerprint exists to catch.
pub async fn outcome_for_decision<'mutation>(
    registry: &Registry,
    name: &ToolName,
    arguments: &serde_json::Value,
    host: &CommandHost<'_>,
    human_approval: HumanApprovalProvenance,
    source: ShellAuthorizationSource,
) -> PermissionOutcome<'mutation> {
    let runs_command = registry
        .get(name)
        .is_some_and(|tool| tool.uses_command_authority(arguments));
    if !runs_command {
        return ordinary_outcome(human_approval);
    }
    let Ok(context) = run_command_context(registry, name, arguments, host).await else {
        return PermissionOutcome::refused(DenialReason::PermissionRequired);
    };
    shell_outcome(&context, human_approval, source)
}

/// What a call becomes once a person has answered about it.
pub async fn outcome_for_response<'mutation>(
    registry: &Registry,
    name: &ToolName,
    arguments: &serde_json::Value,
    host: &CommandHost<'_>,
    response: PromptResponse,
    source: ShellAuthorizationSource,
) -> PermissionOutcome<'mutation> {
    let outcome = match response.answer() {
        PromptAnswer::Deny => PermissionOutcome::refused(DenialReason::UserDenied),
        PromptAnswer::Once => {
            outcome_for_decision(registry, name, arguments, host, HumanApprovalProvenance::Once, source).await
        }
        PromptAnswer::Always => {
            outcome_for_decision(registry, name, arguments, host, HumanApprovalProvenance::Always, source).await
        }
    };
    outcome.with_feedback(response.into_feedback())
}
