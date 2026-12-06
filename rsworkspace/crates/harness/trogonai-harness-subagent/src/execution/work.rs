//! Pure reductions over one child's work queue.

use trogonai_harness_types::time::UnixMillis;

use crate::control_store::Record;
use crate::lifecycle::{Mode, State};
use crate::name::OperationId;
use crate::queue::{QueueStatus, QueuedMessage};
use crate::text::CancellationReason;
use crate::work_events::{TransitionInput, append_revision};

mod constants;

use constants::{ADMISSION_FAILED_REASON, RECOVERY_PAUSED_REASON, RESTART_INTERRUPTED_REASON};

/// What a turn came to when the child stopped running it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkOutcome {
    /// The turn ran to completion and its result was committed.
    Completed,
    /// The turn ended without committing a result.
    Failed,
    /// The turn stopped to have a permission answered.
    AwaitingApproval,
    /// The turn stopped for a reason recovery may resume from.
    Paused,
}

/// Who won when a commit raced a cancellation for the same turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompletionDecision {
    /// The commit landed as asked.
    Committed,
    /// A cancellation reached the record first; the commit was discarded.
    CancellationWon,
    /// The turn named was no longer the one running; nothing changed.
    StaleWork,
}

/// What a queue transition refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TransitionError {
    /// The record's queue was not in a state this transition allows.
    #[error("that queue is not in a state this transition allows")]
    InvalidWorkState,
    /// The reason given for a cancellation was not one this record accepts.
    #[error("that is not a reason this record accepts for a cancellation")]
    InvalidCancellationReason,
}

/// Finds the next FIFO item ready to run.
///
/// Interrupted or approval-blocked work is eligible only when `retry_interrupted`
/// asks for it, and nothing is eligible once an item is already running.
#[must_use]
pub fn next_runnable_index(queue: &[QueuedMessage], retry_interrupted: bool) -> Option<usize> {
    for (index, message) in queue.iter().enumerate() {
        match message.status {
            QueueStatus::Completed | QueueStatus::Failed | QueueStatus::Cancelled => continue,
            QueueStatus::Pending => return Some(index),
            QueueStatus::Interrupted | QueueStatus::AwaitingApproval => {
                return if retry_interrupted { Some(index) } else { None };
            }
            QueueStatus::Running => return None,
        }
    }
    None
}

/// Moves a queued item at `index` to running.
///
/// # Errors
///
/// Returns [`TransitionError::InvalidWorkState`] when `index` is out of
/// bounds, the item is not in a state admission allows, or it carries a
/// cancellation reason from a state other than interrupted.
pub fn admit_work(record: &mut Record, index: usize, timestamp_ms: UnixMillis) -> Result<(), TransitionError> {
    let message = record.queue.get_mut(index).ok_or(TransitionError::InvalidWorkState)?;
    match message.status {
        QueueStatus::Pending | QueueStatus::Interrupted | QueueStatus::AwaitingApproval => {}
        QueueStatus::Running | QueueStatus::Completed | QueueStatus::Failed | QueueStatus::Cancelled => {
            return Err(TransitionError::InvalidWorkState);
        }
    }
    if message.cancellation_reason.is_some() && message.status != QueueStatus::Interrupted {
        return Err(TransitionError::InvalidWorkState);
    }
    let previous = message.status;
    message.cancellation_reason = None;
    message.status = QueueStatus::Running;
    let work_item_id = message.id.clone();

    record.state = State::Running;
    record.updated_at_ms = timestamp_ms;
    append_single_transition(
        record,
        &work_item_id,
        Some(previous),
        QueueStatus::Running,
        None,
        timestamp_ms,
    )
}

/// Fails the queued item at `index` because admission refused to run it.
///
/// The record's own state is recomputed only after the item is marked, so the
/// turn that just failed is not counted as work still remaining. A one-off
/// child ends `Failed`; a persistent one falls back to whatever is left in the
/// queue, or `Idle` when nothing is.
///
/// # Errors
///
/// Returns [`TransitionError::InvalidWorkState`] when `index` is out of bounds
/// or the revision this commits does not fit the record.
pub fn fail_admission(record: &mut Record, index: usize, timestamp_ms: UnixMillis) -> Result<(), TransitionError> {
    let message = record.queue.get_mut(index).ok_or(TransitionError::InvalidWorkState)?;
    let previous = message.status;
    message.status = QueueStatus::Failed;
    let work_item_id = message.id.clone();

    record.updated_at_ms = timestamp_ms;
    record.state = if record.mode == Mode::OneOff {
        State::Failed
    } else {
        remaining_work_state(&record.queue).unwrap_or(State::Idle)
    };
    append_single_transition(
        record,
        &work_item_id,
        Some(previous),
        QueueStatus::Failed,
        Some(
            CancellationReason::new(ADMISSION_FAILED_REASON)
                .expect("the admission-failed reason fits within the bound"),
        ),
        timestamp_ms,
    )
}

/// Finishes the running item named `work_id`, with no failure reason.
///
/// # Errors
///
/// See [`finish_work_with_failure_reason`].
pub fn finish_work(
    record: &mut Record,
    work_id: &OperationId,
    outcome: WorkOutcome,
    timestamp_ms: UnixMillis,
) -> Result<CompletionDecision, TransitionError> {
    finish_work_with_failure_reason(record, work_id, outcome, None, timestamp_ms)
}

/// Finishes the running item named `work_id`.
///
/// `failure_reason` is only meaningful for [`WorkOutcome::Failed`]; passing
/// one alongside any other outcome is refused.
///
/// # Errors
///
/// Returns [`TransitionError::InvalidCancellationReason`] when `failure_reason`
/// is given for an outcome other than [`WorkOutcome::Failed`], or does not fit
/// the bound a cancellation reason accepts. Returns
/// [`TransitionError::InvalidWorkState`] when the revision this commits does
/// not fit the record.
pub fn finish_work_with_failure_reason(
    record: &mut Record,
    work_id: &OperationId,
    outcome: WorkOutcome,
    failure_reason: Option<&str>,
    timestamp_ms: UnixMillis,
) -> Result<CompletionDecision, TransitionError> {
    if outcome != WorkOutcome::Failed && failure_reason.is_some() {
        return Err(TransitionError::InvalidCancellationReason);
    }
    let failure_reason = match failure_reason {
        Some(reason) => Some(CancellationReason::new(reason).ok_or(TransitionError::InvalidCancellationReason)?),
        None => None,
    };

    let Some(message) = find_work(&mut record.queue, work_id) else {
        return Ok(CompletionDecision::StaleWork);
    };
    if message.status == QueueStatus::Cancelled {
        return Ok(CompletionDecision::CancellationWon);
    }
    if message.status != QueueStatus::Running {
        return Ok(CompletionDecision::StaleWork);
    }

    if outcome == WorkOutcome::Paused {
        message.cancellation_reason = Some(
            CancellationReason::new(RECOVERY_PAUSED_REASON).expect("the recovery-paused reason fits within the bound"),
        );
    }
    message.status = match outcome {
        WorkOutcome::Completed => QueueStatus::Completed,
        WorkOutcome::Failed => QueueStatus::Failed,
        WorkOutcome::AwaitingApproval => QueueStatus::AwaitingApproval,
        WorkOutcome::Paused => QueueStatus::Interrupted,
    };
    let current = message.status;
    let work_item_id = message.id.clone();
    let cancellation_reason = message.cancellation_reason.clone();
    record.updated_at_ms = timestamp_ms;

    if matches!(outcome, WorkOutcome::AwaitingApproval | WorkOutcome::Paused) {
        record.state = if outcome == WorkOutcome::AwaitingApproval {
            State::AwaitingApproval
        } else {
            State::Interrupted
        };
        append_single_transition(
            record,
            &work_item_id,
            Some(QueueStatus::Running),
            current,
            cancellation_reason,
            timestamp_ms,
        )?;
        return Ok(CompletionDecision::Committed);
    }

    record.state = match remaining_work_state(&record.queue) {
        Some(state) => state,
        None if record.mode == Mode::OneOff => {
            if outcome == WorkOutcome::Completed {
                State::Completed
            } else {
                State::Failed
            }
        }
        None => State::Idle,
    };
    append_single_transition(
        record,
        &work_item_id,
        Some(QueueStatus::Running),
        current,
        failure_reason,
        timestamp_ms,
    )?;
    Ok(CompletionDecision::Committed)
}

/// Cancels every item in `record`'s queue not already terminal.
///
/// Returns how many items were cancelled.
///
/// # Errors
///
/// Returns [`TransitionError::InvalidCancellationReason`] when `reason` does
/// not fit the bound a cancellation reason accepts. Returns
/// [`TransitionError::InvalidWorkState`] when the revision this commits does
/// not fit the record.
pub fn cancel_work(record: &mut Record, reason: &str, timestamp_ms: UnixMillis) -> Result<usize, TransitionError> {
    let reason = CancellationReason::new(reason).ok_or(TransitionError::InvalidCancellationReason)?;
    let mut transitions = Vec::new();
    for message in &mut record.queue {
        match message.status {
            QueueStatus::Pending | QueueStatus::Running | QueueStatus::AwaitingApproval => {}
            QueueStatus::Completed | QueueStatus::Failed | QueueStatus::Cancelled | QueueStatus::Interrupted => {
                continue;
            }
        }
        let previous = message.status;
        message.cancellation_reason = Some(reason.clone());
        message.status = QueueStatus::Cancelled;
        transitions.push(TransitionInput {
            work_item_id: message.id.clone(),
            previous: Some(previous),
            current: QueueStatus::Cancelled,
            reason: Some(reason.clone()),
        });
    }
    if transitions.is_empty() {
        return Ok(0);
    }
    record.updated_at_ms = timestamp_ms;
    record.state = if record.mode == Mode::OneOff {
        State::Cancelled
    } else {
        remaining_work_state(&record.queue).unwrap_or(State::Idle)
    };
    let count = transitions.len();
    append_revision(record, &transitions, timestamp_ms).map_err(|_| TransitionError::InvalidWorkState)?;
    Ok(count)
}

/// How many items a restart's recovery pass touched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RestartRecovery {
    /// How many items were interrupted because the process restarted mid-turn.
    pub interrupted: usize,
    /// How many items were promoted to completed because they matched a
    /// commit the process made before it restarted.
    pub completed: usize,
}

/// Reconciles `record`'s queue against a restart.
///
/// Every pending, running or approval-blocked item is interrupted, except one
/// named by `committed_work_id`, which is promoted straight to completed
/// instead.
///
/// # Errors
///
/// Returns [`TransitionError::InvalidWorkState`] when the revision this
/// commits does not fit the record.
pub fn recover_after_restart(
    record: &mut Record,
    committed_work_id: Option<&OperationId>,
    timestamp_ms: UnixMillis,
) -> Result<RestartRecovery, TransitionError> {
    let reason = CancellationReason::new(RESTART_INTERRUPTED_REASON)
        .expect("the restart-interrupted reason fits within the bound");
    let mut result = RestartRecovery::default();
    let mut transitions = Vec::new();
    for message in &mut record.queue {
        match message.status {
            QueueStatus::Pending | QueueStatus::Running | QueueStatus::AwaitingApproval => {}
            QueueStatus::Completed | QueueStatus::Failed | QueueStatus::Cancelled | QueueStatus::Interrupted => {
                continue;
            }
        }
        let previous = message.status;
        if let Some(work_id) = committed_work_id
            && previous != QueueStatus::Pending
            && message.id == *work_id
        {
            message.cancellation_reason = None;
            message.status = QueueStatus::Completed;
            result.completed += 1;
            transitions.push(TransitionInput {
                work_item_id: message.id.clone(),
                previous: Some(previous),
                current: QueueStatus::Completed,
                reason: None,
            });
            continue;
        }
        message.cancellation_reason = Some(reason.clone());
        message.status = QueueStatus::Interrupted;
        result.interrupted += 1;
        transitions.push(TransitionInput {
            work_item_id: message.id.clone(),
            previous: Some(previous),
            current: QueueStatus::Interrupted,
            reason: Some(reason.clone()),
        });
    }
    if transitions.is_empty() {
        return Ok(result);
    }
    record.state = if result.interrupted != 0 {
        State::Interrupted
    } else if record.mode == Mode::OneOff {
        State::Completed
    } else {
        State::Idle
    };
    record.updated_at_ms = timestamp_ms;
    append_revision(record, &transitions, timestamp_ms).map_err(|_| TransitionError::InvalidWorkState)?;
    Ok(result)
}

fn append_single_transition(
    record: &mut Record,
    work_item_id: &OperationId,
    previous: Option<QueueStatus>,
    current: QueueStatus,
    reason: Option<CancellationReason>,
    timestamp_ms: UnixMillis,
) -> Result<(), TransitionError> {
    append_revision(
        record,
        &[TransitionInput {
            work_item_id: work_item_id.clone(),
            previous,
            current,
            reason,
        }],
        timestamp_ms,
    )
    .map_err(|_| TransitionError::InvalidWorkState)
}

fn find_work<'queue>(queue: &'queue mut [QueuedMessage], work_id: &OperationId) -> Option<&'queue mut QueuedMessage> {
    queue.iter_mut().find(|message| message.id == *work_id)
}

fn remaining_work_state(queue: &[QueuedMessage]) -> Option<State> {
    for message in queue {
        match message.status {
            QueueStatus::Running => return Some(State::Running),
            QueueStatus::AwaitingApproval => return Some(State::AwaitingApproval),
            QueueStatus::Interrupted => return Some(State::Interrupted),
            QueueStatus::Pending => return Some(State::Queued),
            QueueStatus::Completed | QueueStatus::Failed | QueueStatus::Cancelled => {}
        }
    }
    None
}

#[cfg(test)]
mod tests;
