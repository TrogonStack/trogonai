//! Carrying out a change to a file that was already allowed.
//!
//! Lands in `trogonai-harness-agent` rather than `trogonai-harness-tooling` for the same reason
//! `command_result_mapping` does: everything it returns is a
//! [`ToolExecutionResult`], and that type is the agent's.

use std::fmt::Write as _;

use trogonai_harness_host::FsError;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_text::{MAX_ENCODED_LABEL_BYTES, MAX_ENCODED_PATH_BYTES, TerminalSafe};
use trogonai_harness_tooling::mutation::{
    FileExecutionAuthorization, MutationBinding, PrepareFailure, PreparedFileMutation,
};
use trogonai_harness_tooling::mutation_apply::{
    ApplyRejection, ApplyRejectionReason, ApplyResult, ChangeTrackerHandoff, CommittedFileHandoff,
};
use trogonai_harness_tooling::mutation_commit::{ApplyEnvironment, apply, validate_noop};
use trogonai_harness_tooling::mutation_prepare::{approved_change, prepared_mutation};
use trogonai_harness_tooling::{ModelOutput, OutputLimit};
use trogonai_harness_types::{ContentHash, ToolCall, ToolLifecycleId, ToolName, UnixMillis};

use trogonai_harness_contracts::RetainedFileMutation;
use trogonai_harness_contracts::mutation::{MutationOperation, PolicyEvaluatedFileTargets, TraversalScope};
use trogonai_harness_host::trace_log;

use crate::tool_contracts::{ToolExecutionResult, ToolExecutionStatus};

use crate::constants::{MAX_SUCCESS_BYTES, PREFLIGHT_FAILED, TOOL_TRACE_SCOPE};

/// Why a file mutation could not be carried out at all.
///
/// Neither arm is news the model can act on, which is why neither is a
/// [`ToolExecutionResult`]: a refusal tells the model what to do differently,
/// and these say only that the machine did not answer.
#[derive(Debug, thiserror::Error)]
pub enum ExecutionUnavailableError {
    /// The filesystem could not be read.
    #[error(transparent)]
    Host(#[from] FsError),
    /// The mutation's one commit was already taken.
    #[error("the prepared mutation was already committed")]
    AlreadyCommitted,
}

/// Former name of [`ExecutionUnavailableError`].
pub type ExecutionUnavailable = ExecutionUnavailableError;

/// Prepares what admission left unprepared, commits it, and reports it.
///
/// # Errors
///
/// Returns [`ExecutionUnavailableError`] when the filesystem could not be read at
/// all, or when the one commit this mutation was good for had already been
/// taken. Everything else the sequence can answer is a [`ToolExecutionResult`],
/// because a refusal and a rejection reach the model the same way a commit does.
pub async fn execute(
    env: &ApplyEnvironment<'_>,
    tracer: &Tracer,
    call: &ToolCall,
    authorization: FileExecutionAuthorization<'_>,
    lifecycle_id: Option<ToolLifecycleId>,
) -> Result<ToolExecutionResult, ExecutionUnavailableError> {
    if authorization.prepared().is_some() {
        return commit(env, tracer, call, &authorization, lifecycle_id).await;
    }

    let change = match approved_change(env.directories, authorization.input(), authorization.policy_targets()).await {
        Ok(change) => change,
        Err(PrepareFailure::Refused(refusal)) => return Ok(preflight_failure(refusal.message())),
        Err(PrepareFailure::Host(error)) => return Err(error.into()),
    };

    let binding = MutationBinding::new(call.id.as_str(), &call.arguments_json);
    let targets = authorization.policy_targets().clone();
    let prepared = match prepared_mutation(&change, binding, authorization.input(), targets) {
        Ok(prepared) => prepared,
        Err(refusal) => return Ok(preflight_failure(refusal.message())),
    };

    let authorization = authorization.with_prepared(prepared);
    commit(env, tracer, call, &authorization, lifecycle_id).await
}

/// Commits a mutation that is already prepared, and says what happened.
#[expect(
    clippy::expect_used,
    reason = "both callers attach a prepared mutation to the authorization before committing it"
)]
async fn commit(
    env: &ApplyEnvironment<'_>,
    tracer: &Tracer,
    call: &ToolCall,
    authorization: &FileExecutionAuthorization<'_>,
    lifecycle_id: Option<ToolLifecycleId>,
) -> Result<ToolExecutionResult, ExecutionUnavailableError> {
    let prepared = authorization
        .prepared()
        .expect("the caller prepared the mutation before committing it");

    if prepared.is_noop() {
        if prepared.commit().is_taken() {
            return Err(ExecutionUnavailableError::AlreadyCommitted);
        }
        if let Err(reason) = validate_noop(env, call, prepared).await {
            return Ok(rejection_result(
                prepared.policy_targets(),
                &ApplyRejection::new(reason),
            ));
        }
        return Ok(ToolExecutionResult::success(format!(
            "No changes to {}; it already contains the requested content",
            prepared.display_path()
        )));
    }

    let announcement = success_line(prepared);
    let applied = apply(env, call, authorization)
        .await
        .map_err(|_| ExecutionUnavailableError::AlreadyCommitted)?;

    match applied {
        ApplyResult::Committed(mut handoff) => {
            if let Some(lifecycle_id) = lifecycle_id {
                handoff.attach_full_view(prepared.after_content(), lifecycle_id);
            }
            let mut result = ToolExecutionResult::success(announcement.as_str());
            result.prepared_result_memory = Some(announcement.memory());
            result.committed_file_handoff = Some(handoff);
            Ok(result)
        }
        ApplyResult::Rejected(rejection) => {
            trace_log!(
                tracer,
                TOOL_TRACE_SCOPE,
                "typed file mutation apply rejected call_id={} reason={} residue_count={}",
                call.id.as_str(),
                rejection.reason.label(),
                rejection.created_parent_residue.len()
            );
            Ok(rejection_result(prepared.policy_targets(), &rejection))
        }
    }
}

/// Reports a change a host committed from a retained lease the way a native
/// commit is reported.
///
/// Without this, a component's write reaches the model in the component's own
/// words and never reaches the change tracker, so the same call would read and
/// be remembered differently depending on which side carried it out. Only a
/// lease that holds both sides of the change can be reported this way; any
/// other result, and any result that is not a success, is returned as the host
/// phrased it.
pub(crate) fn report_retained(
    host: ToolExecutionResult,
    retained: &dyn RetainedFileMutation,
    operation: MutationOperation,
    targets: &PolicyEvaluatedFileTargets,
    committed_at: UnixMillis,
    lifecycle_id: Option<ToolLifecycleId>,
) -> ToolExecutionResult {
    let Some(contents) = retained.contents() else {
        return host;
    };
    if host.status != ToolExecutionStatus::Success {
        return host;
    }
    if contents.before == Some(contents.after) {
        return ToolExecutionResult::success(format!(
            "No changes to {}; it already contains the requested content",
            retained.preview().path().as_str()
        ));
    }
    let announcement = committed_line(operation, targets, contents.after.len());
    let mut handoff = CommittedFileHandoff::new(
        retained.preview().clone(),
        ChangeTrackerHandoff {
            operation,
            raw_path: targets.canonical_target_path().to_owned(),
            previous_content: contents.before.map(str::to_owned),
            committed_content: ContentHash::of(contents.after.as_bytes()),
            committed_at,
        },
    );
    if let Some(lifecycle_id) = lifecycle_id {
        handoff.attach_full_view(contents.after, lifecycle_id);
    }
    let mut result = ToolExecutionResult::success(announcement.as_str());
    result.prepared_result_memory = Some(announcement.memory());
    result.committed_file_handoff = Some(Box::new(handoff));
    result
}

/// What the model is told about a change that committed.
#[must_use]
pub fn success_line(prepared: &PreparedFileMutation<'_>) -> ModelOutput {
    committed_line(
        prepared.operation(),
        prepared.policy_targets(),
        prepared.after_content().len(),
    )
}

/// The success line for a change of `bytes` bytes to the target `targets` prove.
fn committed_line(operation: MutationOperation, targets: &PolicyEvaluatedFileTargets, bytes: usize) -> ModelOutput {
    let target = display_target_path(targets);
    let encoded = TerminalSafe::encode(target.as_bytes(), MAX_ENCODED_PATH_BYTES);
    let (verb, tool) = match operation {
        MutationOperation::Write => ("wrote", const { ToolName::from_static("write_file") }),
        MutationOperation::Edit => ("edited", const { ToolName::from_static("edit_file") }),
    };
    let raw = format!("{verb} {} ({bytes} bytes)", encoded.as_str());
    ModelOutput::prepare(
        &tool,
        &raw,
        OutputLimit {
            max_bytes: MAX_SUCCESS_BYTES,
        },
    )
}

/// The path the success line names.
///
/// A target reached through a link out of the workspace is named in full,
/// because the tail of it alone would read as a file inside the workspace. One
/// inside the workspace is named relative to the anchor, which is how the person
/// who approved it was shown it.
fn display_target_path(targets: &PolicyEvaluatedFileTargets) -> &str {
    let canonical = targets.canonical_target_path();
    if targets.anchor().scope == TraversalScope::External {
        return canonical;
    }
    let start = (targets.anchor().path_end + 1).min(canonical.len());
    &canonical[start..]
}

/// A refusal the model can act on, from a check made before anything was written.
fn preflight_failure(message: &str) -> ToolExecutionResult {
    let mut result = ToolExecutionResult::failure(message);
    result.status_detail = Some(PREFLIGHT_FAILED.to_owned());
    result
}

/// What the model is told about an apply that did not commit.
///
/// A directory the apply created on the way in and could not remove again is
/// named, because it is a change to the workspace that outlived the call that
/// made it and nothing else will mention it.
fn rejection_result(targets: &PolicyEvaluatedFileTargets, rejection: &ApplyRejection) -> ToolExecutionResult {
    let mut message = String::from(rejected_because(rejection.reason));
    if !rejection.created_parent_residue.is_empty() {
        message.push_str("; approved parent cleanup residue:");
        for residue in &rejection.created_parent_residue {
            let raw = &targets.canonical_target_path()[..residue.path_end];
            let encoded = TerminalSafe::encode(raw.as_bytes(), MAX_ENCODED_LABEL_BYTES);
            let _ = write!(message, " {} ({})", encoded.as_str(), residue.reason.label());
        }
    }

    let mut result = ToolExecutionResult::failure(message);
    result.status_detail = Some(
        match rejection.reason {
            ApplyRejectionReason::StalePreimage => "stale preview",
            ApplyRejectionReason::Cancelled => "cancelled",
            _ => "rejected",
        }
        .to_owned(),
    );
    result
}

/// The sentence each rejection is reported in.
const fn rejected_because(reason: ApplyRejectionReason) -> &'static str {
    match reason {
        ApplyRejectionReason::BindingMismatch => "file mutation rejected because the approved call no longer matches",
        ApplyRejectionReason::StalePreimage => {
            "file mutation rejected because the file changed after preview; \
             make a new tool call for a fresh preview"
        }
        ApplyRejectionReason::Cancelled => "file mutation cancelled before commit",
        ApplyRejectionReason::TraversalChanged => "file mutation rejected because the approved path traversal changed",
        ApplyRejectionReason::StagedSourceChanged => {
            "file mutation rejected because the staged file changed before commit"
        }
        ApplyRejectionReason::IoFailure => "file mutation failed before commit",
    }
}

#[cfg(test)]
mod tests;
