//! What a stored turn says about itself once it is over.

pub use crate::constants::AWAITING_APPROVAL_TOOL_OUTPUT;
pub use crate::constants::INTERRUPTED_BEFORE_COMPLETION_OUTPUT;
pub use crate::constants::INTERRUPTED_TOOL_OUTPUT;
pub use crate::constants::INTERRUPTED_TURN_CONTEXT;
use crate::constants::MAX_PUBLIC_HANDLE_BYTES;
use crate::constants::MODEL_HANDLE_PREFIX;
use crate::constants::MODEL_HANDLE_SUFFIX;
use std::borrow::Cow;
use std::path::Path;

use trogonai_harness_types::ExecutionMemory;
use trogonai_harness_types::ToolCallId;
use trogonai_harness_types::history::{HistoryTurn, InterruptedHistoryTurn, InterruptedTerminalReason};
use trogonai_harness_types::id::WorkId;
use trogonai_harness_types::notice::{NoticeTone, SemanticNotice};
use trogonai_harness_types::persisted_result::{PersistedToolResult, PersistedToolStatus};
use trogonai_harness_types::result::CommandOutputReplay;

/// What the transcript says about a turn the user stopped.
#[must_use]
pub fn cancelled_turn_notice() -> SemanticNotice {
    SemanticNotice::new("system", NoticeTone::Cancelled, "cancelled")
}

/// What the transcript says about a turn that broke.
#[must_use]
pub fn failed_turn_notice() -> SemanticNotice {
    SemanticNotice::new("system", NoticeTone::Error, "failed")
}

/// What the transcript says about a turn that ended early.
#[must_use]
pub fn interrupted_turn_notice(reason: InterruptedTerminalReason) -> SemanticNotice {
    match reason {
        InterruptedTerminalReason::Cancelled => cancelled_turn_notice(),
        InterruptedTerminalReason::Failed => failed_turn_notice(),
    }
}

/// Answers every call in `execution` that has no result with [`INTERRUPTED_TOOL_OUTPUT`].
///
/// A provider rejects a call with no result after it, and a model shown the
/// call without one cannot tell it apart from a call it is still waiting on.
/// Returns whether any call needed an answer.
pub fn answer_interrupted_calls(execution: &mut ExecutionMemory) -> bool {
    let mut answered = false;
    for step in &mut execution.tool_steps {
        let unanswered: Vec<_> = step
            .tool_calls
            .iter()
            .filter(|call| step.result_for(&call.id).is_none())
            .map(|call| {
                PersistedToolResult::new(
                    call.id.clone(),
                    call.name.clone(),
                    PersistedToolStatus::Failure,
                    INTERRUPTED_TOOL_OUTPUT,
                )
            })
            .collect();
        answered |= !unanswered.is_empty();
        step.tool_results.extend(unanswered);
    }
    answered
}

/// Answers `call` in `execution` with `to` where it is answered with `from`.
///
/// Returns whether the answer changed; a call answered with anything else,
/// such as what it returned, is left as it is.
pub fn reanswer_call(execution: &mut ExecutionMemory, call: &ToolCallId, from: &str, to: &str) -> bool {
    let Some(result) = execution
        .tool_steps
        .iter_mut()
        .rev()
        .flat_map(|step| step.tool_results.iter_mut())
        .find(|result| &result.call == call)
    else {
        return false;
    };
    if result.output != from {
        return false;
    }
    to.clone_into(&mut result.output);
    true
}

/// What the model is shown for the call a stopped turn had in flight, with the
/// handle of a cancelled command's output when one was kept.
#[must_use]
pub fn format_interrupted_tool_output(entry: &InterruptedHistoryTurn) -> String {
    let replay = entry
        .cancelled_command
        .as_ref()
        .and_then(|presentation| presentation.output_replay.as_ref());
    match replay {
        Some(CommandOutputReplay::Available(descriptor)) if descriptor.handle.len() <= MAX_PUBLIC_HANDLE_BYTES => {
            format!(
                "{INTERRUPTED_TOOL_OUTPUT}{MODEL_HANDLE_PREFIX}{}{MODEL_HANDLE_SUFFIX}",
                descriptor.handle
            )
        }
        _ => INTERRUPTED_TOOL_OUTPUT.to_owned(),
    }
}

/// How a stored image is named inside the session that stores it.
///
/// An absolute path names a place on the machine the turn happened on, which
/// the next machine to read the session does not have. What survives the move
/// is the filename, under the directory the session keeps its images in.
/// Anything already relative is already a locator.
#[must_use]
pub fn project_snapshot_locator(path: &Path) -> Cow<'_, str> {
    if !path.is_absolute() {
        return path.to_string_lossy();
    }
    match path.file_name() {
        Some(name) => Cow::Owned(format!("images/{}", name.to_string_lossy())),
        None => path.to_string_lossy(),
    }
}

/// How an event's work identifier relates to the turn it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkIdAssociation {
    /// Neither the event nor the turn belongs to any managed work.
    None,
    /// The turn is unclaimed and the event's identifier is the one to store.
    CopyEvent,
    /// The turn already carries the identifier the event named.
    AlreadyAssociated,
}

/// An event and a turn disagree about which work the turn belongs to.
///
/// Storing the event's identifier anyway would move a turn from one manager's
/// work to another's, so the association is refused rather than resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the turn and the event name different work")]
pub struct ConflictingWorkIdError;

/// The former name of [`ConflictingWorkIdError`].
pub type ConflictingWorkId = ConflictingWorkIdError;

/// The work a stored turn belongs to, if it belongs to any.
///
/// A summary stands in for turns that have already been folded away, so it
/// belongs to no single piece of work.
#[must_use]
pub fn history_turn_work_id(turn: &HistoryTurn) -> Option<&WorkId> {
    turn.user().and_then(|user| user.work_id.as_ref())
}

/// How this event's work identifier relates to this turn, deciding nothing else.
///
/// Both directions of a mismatch are a conflict: an event with no identifier
/// arriving at a claimed turn is as wrong as an event naming work the turn does
/// not belong to, because in both cases something upstream lost track of which
/// turn it was talking about.
pub fn decide_work_id_association(
    turn: &HistoryTurn,
    event_work_id: Option<&WorkId>,
) -> Result<WorkIdAssociation, ConflictingWorkIdError> {
    let turn_work_id = history_turn_work_id(turn);

    let Some(event_work_id) = event_work_id else {
        return match turn_work_id {
            None => Ok(WorkIdAssociation::None),
            Some(_) => Err(ConflictingWorkIdError),
        };
    };
    if matches!(turn, HistoryTurn::CompactedSummary(_)) {
        return Err(ConflictingWorkIdError);
    }
    match turn_work_id {
        Some(work_id) if work_id == event_work_id => Ok(WorkIdAssociation::AlreadyAssociated),
        Some(_) => Err(ConflictingWorkIdError),
        None => Ok(WorkIdAssociation::CopyEvent),
    }
}

/// Stores the event's work identifier on the turn, if that is what to do.
///
/// A turn that already carries this identifier is left alone, so replaying the
/// same event changes nothing.
pub fn copy_work_id_to_turn(turn: &mut HistoryTurn, work_id: &WorkId) -> Result<(), ConflictingWorkIdError> {
    if decide_work_id_association(turn, Some(work_id))? != WorkIdAssociation::CopyEvent {
        return Ok(());
    }
    if let Some(user) = turn.user_mut() {
        user.work_id = Some(work_id.clone());
    }
    Ok(())
}

#[cfg(test)]
#[path = "turn_tests.rs"]
mod tests;
