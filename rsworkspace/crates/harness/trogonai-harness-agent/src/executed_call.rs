//! Writing down a call that ran.

use trogonai_harness_session::child_store::SessionChildCapability;
use trogonai_harness_types::{ImageAttachment, ToolCall, ToolLifecycleId};

use crate::parallel_execution::report_inner_tool_usage;
use crate::runtime_deps::{
    CommandOutputSink, DiffBlockSink, InteractiveNoticeSink, PermissionFeedbackPublisher, TextEmitter,
    ToolActivityPhase,
};
use crate::runtime_execution_memory::{
    finalize_command_replay, local_result_status, merge_execution_result_memory, prepare_tool_model_output,
};
use crate::tool_batch::{
    BatchRecording, CommittedCall, CommittedFileRecording, OutputPreparation, StepBatch, ToolResultAccounting,
    TurnSuffix, append_permission_feedback_after_tool_result, process_committed_file_result, publish_script_changes,
};
use crate::tool_contracts::{ToolExecutionResult, ToolExecutionStatus};
use crate::tool_presentation::{
    AuthoritativeStart, ExecutedRow, LifecycleDeliveryFailedError, ProvisionalToolStatuses, VisibleRow,
};
use crate::turn_telemetry::ran_outcome;
use crate::vision::attempt::append_authorized_vision_attempt_ids;

use crate::constants::SUBAGENT_TRACE_SCOPE;

/// A result that says two things at once about where it lives.
///
/// A result carrying memory prepared elsewhere, or a completion still to arrive, belongs to a
/// call whose change was committed before it returned. Arriving on any other call means the
/// tool and the runtime disagree about which of them owns the result, and no caller can settle
/// that disagreement.
#[derive(Debug, thiserror::Error)]
pub enum ExecutedCallFailedError {
    /// The result belongs to a call whose change was committed before it
    /// returned, and this call committed none.
    #[error("the result was prepared for a call that committed a change, and this call did not")]
    BelongsElsewhere,
    /// An ending could not be published.
    #[error(transparent)]
    NotDelivered(#[from] LifecycleDeliveryFailedError),
}

/// Former name of [`ExecutedCallFailedError`].
pub type ExecutedCallFailed = ExecutedCallFailedError;

/// Where a call that ran is written down.
pub struct ExecutedStepSeams<'a, 'turn, 'clock> {
    /// The rows this step has open.
    pub statuses: &'a mut ProvisionalToolStatuses,
    /// What the model reads once the step is over.
    pub suffix: &'a mut TurnSuffix<'clock>,
    /// What the step has written down.
    pub batch: &'a mut StepBatch,
    /// Where the step's account of itself goes.
    pub recording: &'a BatchRecording<'turn>,
    /// How much of the result the model may be shown.
    pub output: OutputPreparation,
    /// What the session can still keep of a command's output.
    pub capability: Option<&'a mut SessionChildCapability>,
    /// Where a call that committed a change is written down.
    pub committed: &'a CommittedFileRecording<'a>,
    /// Turn-scoped repeat-failure escalation for identical tool calls.
    pub identical_failure_escalation: &'a mut crate::tool_admission::IdenticalFailureEscalationState,
}

/// What a person is shown of a call that ran.
pub struct ExecutedSurfaces<'a> {
    /// Where text the runtime itself is saying goes.
    pub text: &'a dyn TextEmitter,
    /// Where a change is shown, when a surface draws changes.
    pub diffs: Option<&'a dyn DiffBlockSink>,
    /// Where the command's last output is announced, when the call was one.
    pub commands: Option<&'a dyn CommandOutputSink>,
    /// Where a notice for the person watching goes, when a surface takes one.
    pub interactive: Option<&'a dyn InteractiveNoticeSink>,
    /// Where what a person said while approving the call is shown.
    pub feedback: &'a dyn PermissionFeedbackPublisher,
}

/// What a person said while this call was being approved.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExecutedFeedback<'a> {
    /// What was said while the call itself was approved.
    pub permission: Option<&'a str>,
    /// What was said while a wider sandbox was approved.
    pub widening: Option<&'a str>,
}

/// The images a call was allowed to look at, when it was a vision call.
///
/// Handed in only when the route the turn took carries no images of its own, so
/// the function does not have to ask which route that was.
pub struct SettledVision<'a> {
    /// Which images the turn has stopped waiting on.
    pub settled_ids: &'a mut Vec<usize>,
    /// What the call was allowed to look at.
    pub catalog: &'a [ImageAttachment],
}

/// The one call being written down.
pub struct ExecutedCall<'a> {
    /// The call, as the transcript records it.
    pub call: &'a ToolCall,
    /// The call, as the row was opened for it.
    pub row_call: &'a ToolCall,
    /// Whether this call has a row to close.
    pub start: AuthoritativeStart,
    /// The path the row shows.
    pub file_display_path: Option<&'a str>,
    /// Which row a command was drawing under, when the call was one.
    pub lifecycle: Option<ToolLifecycleId>,
}

/// What writing a call down came to.
#[derive(Debug, PartialEq, Eq)]
pub enum ExecutedSettlement {
    /// The step goes on to whatever it was going to do next.
    Continue,
    /// The call asked for the turn to end here.
    ///
    /// Carries what the model was told, because the trace the caller writes
    /// after the ending names its length.
    FinishTurn(String),
}

/// Writes down one call that ran and was not stopped.
///
/// Three ways out: a call whose file change was committed before it returned is written down by
/// the path that owns committed changes and the step goes on; a call that asked for the turn to
/// end is written down here and the ending is the caller's to perform; and every other call is
/// written down as an ordinary result.
///
/// # Errors
///
/// Returns [`ExecutedCallFailedError`] when a result prepared for a committed change
/// arrives on a call that committed none, or when an ending could not be
/// published.
///
/// # Panics
///
/// Never: the committed path is entered only when the handoff is present.
pub async fn settle_executed_call(
    seams: ExecutedStepSeams<'_, '_, '_>,
    surfaces: &ExecutedSurfaces<'_>,
    executed: ExecutedCall<'_>,
    feedback: ExecutedFeedback<'_>,
    vision: Option<SettledVision<'_>>,
    execution: &mut ToolExecutionResult,
) -> Result<ExecutedSettlement, ExecutedCallFailedError> {
    let ExecutedStepSeams {
        statuses,
        suffix,
        batch,
        recording,
        output,
        identical_failure_escalation,
        capability,
        committed,
    } = seams;
    let ExecutedCall {
        call,
        row_call,
        start,
        file_display_path,
        lifecycle,
    } = executed;
    let succeeded = execution.status == ToolExecutionStatus::Success;

    if let Some(telemetry) = recording.telemetry {
        telemetry.tool_finished(
            call,
            ran_outcome(succeeded),
            execution.skill.as_ref(),
            recording.trace_context,
        );
    }
    if let Some(activity) = recording.activity {
        let phase = if succeeded {
            ToolActivityPhase::Succeeded
        } else {
            ToolActivityPhase::Failed
        };
        let call_id = call.id.as_str();
        let name = call.name.as_str();
        if let Err(error) = activity.record(&call.id, &call.name, phase).await {
            trogonai_harness_host::trace_event!(
                recording.tracer,
                SUBAGENT_TRACE_SCOPE,
                "tool_activity_projection_lag",
                recording.trace_context,
                "call_id={call_id} tool_name={name} phase={phase:?} outcome={error:?}"
            );
        }
    }

    if let Some(handoff) = &execution.committed_file_handoff {
        process_committed_file_result(
            suffix,
            batch,
            committed,
            CommittedCall {
                call,
                row_call,
                execution,
                handoff,
                row: executed_row(start),
                file_display_path,
            },
        )
        .await;
        append_feedback(batch, surfaces.feedback, call, feedback.permission).await;
        return Ok(ExecutedSettlement::Continue);
    }

    if execution.prepared_result_memory.is_some() || execution.deferred_tool_completion.is_some() {
        return Err(ExecutedCallFailedError::BelongsElsewhere);
    }

    if let Some(vision) = vision {
        append_authorized_vision_attempt_ids(vision.settled_ids, call, vision.catalog);
    }

    report_inner_tool_usage(recording.inner_usage, &call.name, execution);
    if let Some(journal) = recording.network {
        journal.record_tool_calls(&call.id, execution);
    }

    if let Some(entry) = &execution.diff_entry
        && let Some(diffs) = surfaces.diffs
    {
        diffs.push_diff_block(entry).await;
    }

    publish_script_changes(committed, batch, call, &execution.script_changes).await;

    let prepared = prepare_tool_model_output(output.store_available, output.limit, call, &execution.model_output);
    let mut memory = merge_execution_result_memory(prepared.memory().clone(), execution);
    if let Some(capture) = execution.command_replay_capture.as_deref_mut()
        && let Some(replay) = finalize_command_replay(recording.tracer, call, &prepared, capability, capture).await
    {
        memory = memory.replayable(replay);
    }
    let told = prepared.model_output().to_owned();

    statuses.finish_executed_call(
        recording.rows,
        row_call,
        start,
        file_display_path,
        ExecutedRow {
            result: execution,
            safe_result: &told,
            result_memory: memory.clone(),
            diff_entry: execution.diff_entry.as_ref(),
        },
    )?;

    if let Some(commands) = surfaces.commands
        && let Some(lifecycle) = lifecycle
    {
        commands.complete(lifecycle).await?;
    }

    for notice in &execution.context_notices {
        recording.notices.push_context(notice).await;
    }

    if execution.finish_turn {
        suffix.append_tool_result(
            batch,
            call,
            &told,
            Some(memory),
            ToolResultAccounting {
                counts_as_error: !succeeded || trogonai_harness_contracts::is_failure(&told),
                records_completion: succeeded,
                status: Some(local_result_status(succeeded, &told)),
                ..ToolResultAccounting::default()
            },
            Some(identical_failure_escalation),
        );
        append_feedback(batch, surfaces.feedback, call, feedback.permission).await;
        append_feedback(batch, surfaces.feedback, call, feedback.widening).await;
        suffix.drain_pending_feedback(batch);
        announce_ending_notices(recording, surfaces, execution).await;
        return Ok(ExecutedSettlement::FinishTurn(told));
    }

    suffix.append_ordinary_executed_result(
        recording.rows.registry,
        batch,
        call,
        &told,
        memory,
        execution,
        Some(identical_failure_escalation),
    );
    if let Some(notice) = &execution.system_notice {
        suffix.append_system_notice(notice);
    }
    announce_interactive_notice(recording, surfaces, execution).await;
    append_feedback(batch, surfaces.feedback, call, feedback.permission).await;
    append_feedback(batch, surfaces.feedback, call, feedback.widening).await;

    Ok(ExecutedSettlement::Continue)
}

/// Writes down a code-mode program the turn was stopped during, when it had
/// already changed something or run a command.
///
/// Any other stopped call is left to the turn's ending, which says only that it
/// may have executed. Here it is known what did, so the program's own account
/// is its result, and its changes are published as they would have been.
pub(crate) async fn settle_stopped_script(
    suffix: &mut TurnSuffix<'_>,
    batch: &mut StepBatch,
    committed: &CommittedFileRecording<'_>,
    output: OutputPreparation,
    call: &ToolCall,
    execution: &ToolExecutionResult,
) {
    publish_script_changes(committed, batch, call, &execution.script_changes).await;
    let prepared = prepare_tool_model_output(output.store_available, output.limit, call, &execution.model_output);
    let memory = merge_execution_result_memory(prepared.memory().clone(), execution);
    suffix.append_tool_result(
        batch,
        call,
        prepared.model_output(),
        Some(memory),
        ToolResultAccounting {
            counts_as_error: true,
            records_completion: true,
            marks_write: execution.script_changes.wrote_files(),
            status: Some(trogonai_harness_types::PersistedToolStatus::Failure),
            ..ToolResultAccounting::default()
        },
        None,
    );
}

/// Whether the row the call was drawing is still open.
const fn executed_row(start: AuthoritativeStart) -> VisibleRow {
    match start {
        AuthoritativeStart::Published => VisibleRow::Open,
        AuthoritativeStart::Withheld => VisibleRow::Never,
    }
}

/// Hands one line of what a person said to the step and to the surface.
async fn append_feedback(
    batch: &mut StepBatch,
    publisher: &dyn PermissionFeedbackPublisher,
    call: &ToolCall,
    said: Option<&str>,
) {
    let Some(said) = said else {
        return;
    };
    append_permission_feedback_after_tool_result(batch, publisher, &call.id, &[said]).await;
}

/// Says what a call that ends the turn had to say.
///
/// It does not fall back to the first notice's body the way an ordinary call does, because a
/// turn that is ending has already shown the person everything it is going to.
async fn announce_ending_notices(
    recording: &BatchRecording<'_>,
    surfaces: &ExecutedSurfaces<'_>,
    execution: &ToolExecutionResult,
) {
    if let (Some(interactive), Some(notice)) = (surfaces.interactive, execution.interactive_notice.as_ref()) {
        interactive.push_interactive(notice).await;
        return;
    }
    if let Some(notice) = &execution.system_notice {
        recording.notices.push_system(notice).await;
    }
}

/// Says what an ordinary call had to say to the person watching.
async fn announce_interactive_notice(
    recording: &BatchRecording<'_>,
    surfaces: &ExecutedSurfaces<'_>,
    execution: &ToolExecutionResult,
) {
    let Some(notice) = &execution.interactive_notice else {
        return;
    };
    match surfaces.interactive {
        Some(interactive) => interactive.push_interactive(notice).await,
        None => recording.notices.push_system(&notice.body).await,
    }
}

#[cfg(test)]
mod tests;
