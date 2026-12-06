//! What settles an ordinary call, before anybody is asked about it.

use trogonai_harness_contracts::{ApprovalPolicy, DenialReason, PermissionMode};
use trogonai_harness_permissions::classification::ReviewRequest;
use trogonai_harness_types::ToolCall;

pub use crate::admission_context::OrdinaryAdmission;
use crate::command_admission::{
    CommandExecutionAuthority, DefaultApproval, HumanApprovalProvenance, PermissionOutcome, ToolExecutionAuthority,
    default_for_run_command,
};
use crate::permission_outcome::ordinary_outcome;
use crate::registry::Registry;
use crate::run_command::{CommandHost, run_command_context};
use crate::tool_admission::CallAdmission;

/// What a command may do with nothing but its own shape behind it.
///
/// A command that cannot be settled at all is refused rather than admitted,
/// because the authority is only meaningful for a request that still exists.
pub async fn default_run_command_outcome<'mutation>(
    registry: &Registry,
    call: &ToolCall,
    arguments: &serde_json::Value,
    host: &CommandHost<'_>,
) -> PermissionOutcome<'mutation> {
    let Ok(context) = run_command_context(registry, &call.name, arguments, host).await else {
        return PermissionOutcome::refused(DenialReason::PermissionRequired);
    };
    match default_for_run_command(&context) {
        DefaultApproval::DirectOnly(fingerprint) => PermissionOutcome::admitted(ToolExecutionAuthority::RunCommand(
            CommandExecutionAuthority::DirectOnly(fingerprint),
        )),
        DefaultApproval::ApprovalRequired(_) => PermissionOutcome::refused(DenialReason::PermissionRequired),
    }
}

impl OrdinaryAdmission<'_> {
    /// The rung the call is settled on.
    pub async fn outcome<'mutation>(
        &self,
        call: &ToolCall,
        arguments: &serde_json::Value,
        request: Option<&ReviewRequest<'_>>,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> PermissionOutcome<'mutation> {
        if let Some(settled) = self.settled_before_review(call, arguments).await {
            return settled;
        }
        self.reviewed(call, arguments, request, cancel).await
    }

    /// What the reviewer makes of a call only it is left to settle, or the
    /// recoverable refusal when there is nothing to ask it.
    pub async fn reviewed<'mutation>(
        &self,
        call: &ToolCall,
        arguments: &serde_json::Value,
        request: Option<&ReviewRequest<'_>>,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> PermissionOutcome<'mutation> {
        let Some(request) = request else {
            return self.review.unavailable(call);
        };
        self.review.outcome(call, arguments, request, self, None, cancel).await
    }

    /// The rung the call is settled on before the reviewer, or `None` when
    /// only the reviewer is left to settle it.
    ///
    /// Split from [`Self::outcome`] so a caller can put together what the
    /// reviewer would be asked only for a call that reaches it.
    pub async fn settled_before_review<'mutation>(
        &self,
        call: &ToolCall,
        arguments: &serde_json::Value,
    ) -> Option<PermissionOutcome<'mutation>> {
        let admission = CallAdmission::of(self.registry, &call.name, arguments);
        let runs_command = self
            .registry
            .get(&call.name)
            .is_some_and(|tool| tool.uses_command_authority(arguments));
        if runs_command {
            let settled = default_run_command_outcome(self.registry, call, arguments, self.host).await;
            if !settled.is_denied() {
                return Some(settled);
            }
        }
        let automatic = self.mode == PermissionMode::Auto;
        if admission.approval_policy() == ApprovalPolicy::AskOnly {
            return Some(if automatic {
                ordinary_outcome(HumanApprovalProvenance::None)
            } else {
                PermissionOutcome::refused(DenialReason::PermissionRequired)
            });
        }
        if automatic && !runs_command && !self.dynamic && admission.reads_only() {
            return Some(ordinary_outcome(HumanApprovalProvenance::None));
        }
        if !runs_command && !admission.requires_approval() && !self.dynamic {
            return Some(ordinary_outcome(HumanApprovalProvenance::None));
        }
        if !automatic {
            return Some(PermissionOutcome::refused(DenialReason::PermissionRequired));
        }
        None
    }
}
