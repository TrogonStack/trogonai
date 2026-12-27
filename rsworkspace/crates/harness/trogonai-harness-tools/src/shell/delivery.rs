//! Formatting one prepared observation and handing its delivery to the runtime.

use std::sync::Arc;

use trogonai_harness_tooling::command_contract::{CommandResult, CommandStatus, StatusProjection};
use trogonai_harness_tooling::managed_execution::{PreparedSnapshot, Runtime, Snapshot, SnapshotState};
use trogonai_harness_tooling::{CommitError, ResultCommitToken};
use trogonai_harness_types::{
    CommandOutputReplay, CommandOutputReplayDescriptor, CommandProcessOutcome, ToolResultMemory,
};

use super::errors::runtime_failure;
use super::snapshot::{SnapshotFormatError, format_snapshot_with_limit, snapshot_failed, stop_result_failed};

mod constants;
pub(super) use constants::TIMED_OUT;

/// What a finished shell call produced besides the model-facing body.
#[derive(Debug, Default)]
pub struct PublishedMetadata {
    /// The stored command record, when a sink asked for one.
    pub command_result_json: Option<String>,
    /// What the session remembers about this result.
    pub tool_result_memory: Option<ToolResultMemory>,
    /// A deferred commit of managed delivery, when the caller asked for one.
    pub result_commit_token: Option<ResultCommitToken>,
}

/// Whether the observation belongs to a command or a stop action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishAction {
    /// A run or interact observation.
    Command,
    /// A stop observation.
    Stop,
}

/// Why finishing a prepared observation failed.
#[derive(Debug, thiserror::Error)]
pub enum FinishError {
    /// The formatted body could not be built.
    #[error("{0}")]
    Failed(String),
    /// The runtime raised an error.
    #[error("{0}")]
    Runtime(String),
}

impl FinishError {
    fn failed(message: impl Into<String>) -> Self {
        Self::Failed(message.into())
    }
}

/// Formats one prepared observation and settles its delivery.
///
/// # Errors
///
/// [`FinishError`] when formatting, metadata publication, or delivery fails.
pub fn finish_prepared(
    runtime: &Arc<Runtime>,
    prepared: PreparedSnapshot,
    action: FinishAction,
    max_tool_result_bytes: usize,
    publish_memory: bool,
    publish_command_result: bool,
    result_commit_sink: Option<&mut Option<ResultCommitToken>>,
) -> Result<(String, bool, PublishedMetadata), FinishError> {
    let body = format_snapshot_with_limit(&prepared.snapshot, None, max_tool_result_bytes).map_err(|error| {
        let _ = runtime.cancel_delivery(&prepared.snapshot.execution_id, prepared.reservation_id);
        match error {
            SnapshotFormatError::TooLarge => FinishError::failed("shell result is unavailable"),
        }
    })?;
    let mut metadata = PublishedMetadata::default();
    publish_snapshot_metadata(
        &prepared.snapshot,
        publish_memory,
        publish_command_result,
        &mut metadata,
    );
    handoff_prepared_delivery(runtime, prepared.reservation_id, result_commit_sink)
        .map_err(|_| FinishError::failed("shell result commit failed"))?;
    let failed = match action {
        FinishAction::Command => snapshot_failed(&prepared.snapshot),
        FinishAction::Stop => stop_result_failed(prepared.snapshot.state),
    };
    Ok((body, failed, metadata))
}

/// Formats one interact observation that accepted input bytes.
///
/// # Errors
///
/// [`FinishError`] when formatting, metadata publication, or delivery fails.
pub fn finish_prepared_with_accepted(
    runtime: &Arc<Runtime>,
    prepared: PreparedSnapshot,
    accepted_bytes: u32,
    max_tool_result_bytes: usize,
    publish_memory: bool,
    publish_command_result: bool,
    result_commit_sink: Option<&mut Option<ResultCommitToken>>,
) -> Result<(String, PublishedMetadata), FinishError> {
    let body = format_snapshot_with_limit(&prepared.snapshot, Some(accepted_bytes), max_tool_result_bytes).map_err(
        |error| {
            let _ = runtime.cancel_delivery(&prepared.snapshot.execution_id, prepared.reservation_id);
            match error {
                SnapshotFormatError::TooLarge => FinishError::failed("shell result is unavailable"),
            }
        },
    )?;
    let mut metadata = PublishedMetadata::default();
    publish_snapshot_metadata(
        &prepared.snapshot,
        publish_memory,
        publish_command_result,
        &mut metadata,
    );
    handoff_prepared_delivery(runtime, prepared.reservation_id, result_commit_sink)
        .map_err(|error| FinishError::Runtime(runtime_failure(&error)))?;
    Ok((body, metadata))
}

/// The record of a run `snapshot` saw the end of, or nothing while it still runs.
pub(super) fn command_result(snapshot: &Snapshot) -> Option<CommandResult> {
    let status: Option<CommandStatus> = match snapshot.state {
        SnapshotState::Completed(status) => Some(status),
        SnapshotState::Stopped(status) => status,
        SnapshotState::Lost => Some(CommandStatus::Indeterminate),
        SnapshotState::Running => return None,
    };
    let projection = status.map(CommandStatus::project).unwrap_or(StatusProjection {
        exit_code: None,
        signal: None,
        termination_indeterminate: false,
    });
    Some(CommandResult {
        command: snapshot.command.clone(),
        cwd: snapshot.cwd.clone(),
        exit_code: projection.exit_code,
        signal: projection.signal,
        timed_out: snapshot.error_name.as_deref() == Some(TIMED_OUT),
        termination_indeterminate: projection.termination_indeterminate,
        output_incomplete: snapshot.output_incomplete,
        duration_ms: snapshot.duration_ms,
        stdout_bytes: snapshot.stdout_bytes,
        stderr_bytes: snapshot.stderr_bytes,
        truncated: snapshot.output_truncated,
        output_file: snapshot.output_file.clone(),
        stdout_file: None,
        stderr_file: None,
    })
}

/// Writes command metadata for a terminal observation.
///
/// # Errors
///
/// When replay handle duplication fails.
pub fn publish_snapshot_metadata(
    snapshot: &Snapshot,
    publish_memory: bool,
    publish_command_result: bool,
    out: &mut PublishedMetadata,
) {
    if !publish_memory && !publish_command_result {
        return;
    }
    let Some(command_result) = command_result(snapshot) else {
        return;
    };
    let mut memory = ToolResultMemory::inline(
        snapshot.stdout_bytes + snapshot.stderr_bytes,
        snapshot.stdout_bytes + snapshot.stderr_bytes,
        snapshot.output_truncated,
    );
    if publish_memory && let Some(handle) = snapshot.output_file.as_ref() {
        memory = memory.replayable(CommandOutputReplay::Available(CommandOutputReplayDescriptor {
            handle: handle.clone(),
            framed_bytes: snapshot.output_framed_bytes,
        }));
    }
    let completed = matches!(snapshot.state, SnapshotState::Completed(_));
    if command_result.timed_out {
        memory = memory.ending(CommandProcessOutcome::TimedOut);
    } else if completed {
        if let Some(signal) = command_result.signal {
            memory = memory.ending(CommandProcessOutcome::Signaled { signal });
        } else if let Some(exit_code) = command_result.exit_code
            && exit_code != 0
        {
            memory = memory.ending(CommandProcessOutcome::Exited { code: exit_code });
        }
    }
    if publish_command_result {
        out.command_result_json = Some(command_result.to_json());
    }
    if publish_memory {
        out.tool_result_memory = Some(memory);
    }
}

fn handoff_prepared_delivery(
    runtime: &Arc<Runtime>,
    reservation_id: u64,
    result_commit_sink: Option<&mut Option<ResultCommitToken>>,
) -> Result<(), CommitError> {
    let Some(sink) = result_commit_sink else {
        return runtime
            .commit_reservation(reservation_id)
            .map_err(|error| CommitError::new(error.to_string()));
    };
    let runtime = Arc::clone(runtime);
    *sink = Some(ResultCommitToken::new(
        reservation_id,
        {
            let runtime = Arc::clone(&runtime);
            move |identity| {
                runtime
                    .commit_reservation(identity)
                    .map_err(|error| CommitError::new(error.to_string()))
            }
        },
        {
            let runtime = Arc::clone(&runtime);
            move |identity| {
                let _ = runtime.cancel_reservation(identity);
            }
        },
    ));
    Ok(())
}

#[cfg(test)]
mod tests;
