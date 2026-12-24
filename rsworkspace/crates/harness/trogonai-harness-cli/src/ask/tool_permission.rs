//! Headless tool admission and permission presentation.
//!
//! Shared policy evaluation delegates to [`AcpAdmission`] and
//! [`trogonai_harness_acp::permission_target_for_call`] so headless and ACP consumers evaluate the
//! same [`trogonai_harness_tooling::CallJudgement`] and
//! [`trogonai_harness_tooling::ResolvedAdmission`] values. CLI-specific adapters supply interactive
//! presentation only when a person is available.

#![cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the tool_world.rs and agent_deps.rs wiring that calls these still has to \
                  land; this stays true while any item here has no caller"
    )
)]

use trogonai_harness_acp::prompt::tool_permission::{
    AcpAdmission, permission_target_for_call as acp_permission_target_for_call,
};
use trogonai_harness_agent::runtime_deps::{FailedCallRecorder, RejectedCallRecorder};
use trogonai_harness_agent::tool_contracts::{LivePermissionRevalidation, LiveToolAuthority, ToolExecutionResult};
use trogonai_harness_agent::tool_presentation::ToolActionDescriber;
use trogonai_harness_contracts::permission::{DenialReason, PermissionMode};
use trogonai_harness_permissions::classification::ReviewTurnContext;
use trogonai_harness_tooling::command_admission::{PermissionOutcome, PermissionRequirement};
use trogonai_harness_tooling::{
    CallJudgement, CallTargetError, FileMutationPreflight, ResolvedAdmission, RevalidationError,
};
use trogonai_harness_types::ToolCall;

use super::run::AskContext;
use super::tool_records::{RecordedStatus, append_tool_call_record_best_effort};
use trogonai_harness_host::HttpTransport;

/// Preserves the exact error type of a permission-outcome failure.
pub(crate) fn fail_permission_outcome<E: Into<CliPermissionError>>(
    error: E,
) -> Result<PermissionOutcome<'static>, CliPermissionError> {
    Err(error.into())
}

/// What one CLI call is admitted against, with its live authority applied.
pub(crate) fn cli_admission_context<'call>(
    base: ResolvedAdmission<'call>,
    live: Option<&'call LiveToolAuthority>,
) -> AcpAdmission<'call> {
    AcpAdmission::new(base, live)
}

/// The name `name` is judged against, under `judgement`.
///
/// # Errors
///
/// Returns whatever the ACP free function this forwards to could not settle.
pub(crate) async fn permission_target_for_call(
    judgement: &CallJudgement<'_>,
    name: &trogonai_harness_types::ToolName,
    arguments: &serde_json::Value,
) -> Result<String, CallTargetError> {
    acp_permission_target_for_call(judgement, name, arguments).await
}

/// The call needed a person to approve it, but this run cannot ask one.
#[derive(Debug, thiserror::Error)]
#[error("permission required for tool execution in noninteractive mode")]
pub(crate) struct NonInteractivePermissionRequiredError;

/// Everything that can go wrong asking for a tool's permission outcome from
/// a headless run: the ladder itself could not settle the call, or it
/// settled on "ask a person" with nobody to ask.
#[derive(Debug, thiserror::Error)]
pub(crate) enum CliPermissionError {
    #[error(transparent)]
    Revalidation(#[from] RevalidationError),
    #[error(transparent)]
    NonInteractive(#[from] NonInteractivePermissionRequiredError),
}

/// Returns `(headline, reason, hint)`, split out from the [`AskContext`]-bound
/// half of `finishCliPermissionOutcome` so the choice among the three fixed
/// messages is testable without building one.
fn blocked_action_guidance(
    requirement: PermissionRequirement,
    permission_mode: PermissionMode,
) -> (&'static str, &'static str, &'static str) {
    match requirement {
        PermissionRequirement::ConfiguredRule => (
            "trogonai-agent ask: permission required by configured rule",
            "noninteractive_permission_prompt_unavailable",
            "trogonai-agent ask: rerun in the interactive shell to approve this action, or add a narrow matching permission rule before retrying\n",
        ),
        PermissionRequirement::ApprovalRequired => (
            "trogonai-agent ask: permission required for tool execution in noninteractive mode",
            "noninteractive_permission_prompt_unavailable",
            if matches!(permission_mode, PermissionMode::Auto) {
                "trogonai-agent ask: human approval is required for this action; use the interactive shell to approve it, or add a narrow matching permission rule\n"
            } else {
                "trogonai-agent ask: rerun with --auto to review this exact action automatically, or use the interactive shell to approve it\n"
            },
        ),
    }
}

/// Tells a person why a call is blocked, records the call as rejected, and
/// turns a permission-required outcome into an error; anything else passes
/// through unchanged.
pub(crate) fn finish_cli_permission_outcome<'ctx, 'mutation, T: HttpTransport + Clone + 'static>(
    ctx: &AskContext<'ctx, T>,
    call: &ToolCall,
    permission_mode: PermissionMode,
    outcome: PermissionOutcome<'mutation>,
) -> Result<PermissionOutcome<'mutation>, NonInteractivePermissionRequiredError> {
    let requirement = match outcome {
        PermissionOutcome::Refused {
            denial: DenialReason::PermissionRequired,
            requirement,
            ..
        } => requirement.unwrap_or(PermissionRequirement::ApprovalRequired),
        other => return Ok(other),
    };
    let label = ctx.describe(call, None, &[]);
    let (headline, reason, hint) = blocked_action_guidance(requirement, permission_mode);
    ctx.write_blocked_action_guidance(headline, &label, reason, hint);
    record_tool_call_rejected(ctx, call, "Permission required", None);
    Err(NonInteractivePermissionRequiredError)
}

/// Where a call nobody could be asked about is finished for a headless run.
///
/// [`super::tool_world::AskCallPermission`] is not generic over the transport,
/// so it reaches [`finish_cli_permission_outcome`] through this.
pub(crate) trait UnaskedPermission {
    /// See [`finish_cli_permission_outcome`].
    ///
    /// # Errors
    ///
    /// Returns [`NonInteractivePermissionRequiredError`] when `outcome` needed a
    /// person's approval.
    fn finish<'mutation>(
        &self,
        call: &ToolCall,
        permission_mode: PermissionMode,
        outcome: PermissionOutcome<'mutation>,
    ) -> Result<PermissionOutcome<'mutation>, NonInteractivePermissionRequiredError>;
}

impl<'ctx, T: HttpTransport + Clone + 'static> UnaskedPermission for AskContext<'ctx, T> {
    fn finish<'mutation>(
        &self,
        call: &ToolCall,
        permission_mode: PermissionMode,
        outcome: PermissionOutcome<'mutation>,
    ) -> Result<PermissionOutcome<'mutation>, NonInteractivePermissionRequiredError> {
        finish_cli_permission_outcome(self, call, permission_mode, outcome)
    }
}

/// Records one call the run's own tool execution failed, for the run's own
/// JSON output.
///
/// That builds a `ToolCallRecord` from it, and that record has no field for the text: it is read there and dropped, never stored.
pub(crate) fn record_tool_call_failed<'ctx, T: HttpTransport + Clone + 'static>(
    ctx: &AskContext<'ctx, T>,
    call: &ToolCall,
    model_output: &str,
    command_result_json: Option<String>,
) {
    if !ctx.output_mode.captures_json() {
        return;
    }
    let result = ToolExecutionResult {
        command_result_json,
        ..ToolExecutionResult::failure(model_output)
    };
    append_tool_call_record_best_effort(
        &ctx.tool_call_records,
        call,
        RecordedStatus::Error,
        Some(&result),
        Some(trogonai_harness_tooling::ToolCallOutcome::ToolFailed),
        Some("tool_failed"),
    );
}

#[async_trait::async_trait(?Send)]
impl<'ctx, T: HttpTransport + Clone + 'static> FailedCallRecorder for AskContext<'ctx, T> {
    async fn record(&self, call: &ToolCall, model_output: &str, command_result_json: Option<&str>) {
        record_tool_call_failed(self, call, model_output, command_result_json.map(str::to_owned));
    }
}

/// Records one call the run rejected, for the run's own JSON output.
///
/// As with [`record_tool_call_failed`] just above, `model_output` only ever reaches [`ToolExecutionResult::failure`]; [`super::run::ToolCallRecord`] has no field for it and never stores it.
pub(crate) fn record_tool_call_rejected<'ctx, T: HttpTransport + Clone + 'static>(
    ctx: &AskContext<'ctx, T>,
    call: &ToolCall,
    model_output: &str,
    command_result_json: Option<String>,
) {
    if !ctx.output_mode.captures_json() {
        return;
    }
    let result = ToolExecutionResult {
        command_result_json,
        ..ToolExecutionResult::failure(model_output)
    };
    append_tool_call_record_best_effort(
        &ctx.tool_call_records,
        call,
        RecordedStatus::Error,
        Some(&result),
        Some(trogonai_harness_tooling::ToolCallOutcome::Rejected),
        Some("rejected"),
    );
}

/// Mirrors [`FailedCallRecorder for AskContext`] immediately above: the production seam a genuine policy denial reaches through `trogonai_harness_agent::step_run::settle_denied_call`'s `seams.recording.rejected`.
#[async_trait::async_trait(?Send)]
impl<'ctx, T: HttpTransport + Clone + 'static> RejectedCallRecorder for AskContext<'ctx, T> {
    async fn record(&self, call: &ToolCall, model_output: &str, command_result_json: Option<&str>) {
        record_tool_call_rejected(self, call, model_output, command_result_json.map(str::to_owned));
    }
}

/// What a prepared change to a file may do, finished for a headless run.
pub(crate) async fn request_prepared_file_mutation_permission_outcome_for_runtime<
    'ctx,
    'call,
    'change,
    T: HttpTransport + Clone + 'static,
>(
    ctx: &AskContext<'ctx, T>,
    base: ResolvedAdmission<'call>,
    live: Option<&'call LiveToolAuthority>,
    preflight: FileMutationPreflight<'change>,
    call: &ToolCall,
    review_turn: Option<ReviewTurnContext<'_>>,
    permission_mode: PermissionMode,
) -> Result<PermissionOutcome<'change>, NonInteractivePermissionRequiredError> {
    let admission = cli_admission_context(base, live);
    let outcome = admission
        .prepared_file_mutation_permission(preflight, call, review_turn)
        .await;
    finish_cli_permission_outcome(ctx, call, permission_mode, outcome)
}

/// What a call may do, or why it may not, finished for a headless run, with
/// no live authority and no review turn.
///
/// # Errors
///
/// Returns [`CliPermissionError`] when the ladder cannot settle the call, or
/// when it settled on asking a person this run cannot ask.
pub(crate) async fn request_tool_permission_outcome<'ctx, 'call, 'mutation, T: HttpTransport + Clone + 'static>(
    ctx: &AskContext<'ctx, T>,
    base: ResolvedAdmission<'call>,
    call: &ToolCall,
    arguments: &serde_json::Value,
    permission_mode: PermissionMode,
) -> Result<PermissionOutcome<'mutation>, CliPermissionError> {
    let admission = cli_admission_context(base, None);
    let outcome = admission.tool_permission(call, arguments, None, None).await?;
    Ok(finish_cli_permission_outcome(ctx, call, permission_mode, outcome)?)
}

/// What a call may do, or why it may not, finished for a headless run, with
/// a live authority, a review request, and an optional revalidation.
///
/// # Errors
///
/// Returns [`CliPermissionError`] when the ladder cannot settle the call, or
/// when it settled on asking a person this run cannot ask.
#[expect(
    clippy::too_many_arguments,
    reason = "one argument per admission input, plus the call this asks about and the mode \
              finishing needs"
)]
pub(crate) async fn request_tool_permission_outcome_with_request<
    'ctx,
    'call,
    'mutation,
    T: HttpTransport + Clone + 'static,
>(
    ctx: &AskContext<'ctx, T>,
    base: ResolvedAdmission<'call>,
    live: Option<&'call LiveToolAuthority>,
    call: &ToolCall,
    arguments: &serde_json::Value,
    review: Option<ReviewTurnContext<'_>>,
    revalidation: Option<&LivePermissionRevalidation<'_>>,
    permission_mode: PermissionMode,
) -> Result<PermissionOutcome<'mutation>, CliPermissionError> {
    let admission = cli_admission_context(base, live);
    let outcome = admission.tool_permission(call, arguments, review, revalidation).await?;
    Ok(finish_cli_permission_outcome(ctx, call, permission_mode, outcome)?)
}

#[cfg(test)]
mod tests;
