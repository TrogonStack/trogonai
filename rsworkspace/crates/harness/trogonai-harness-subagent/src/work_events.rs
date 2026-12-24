//! Adding a revision to a child's record without publishing it.
//!
//! The approval pair are the reason this is separate from the store at all. A
//! child waiting for a person and a child running again are two facts that
//! have to be true in the record *before* anybody can see them, or a waiter
//! wakes to a record that does not yet say what woke it.

use trogonai_harness_types::time::UnixMillis;

use crate::control_store::Record;
use crate::event::{Event, EventKind};
use crate::lifecycle::State;
use crate::name::OperationId;
use crate::queue::{QueueStatus, QueuedMessage};
use crate::text::CancellationReason;

/// One move a piece of work makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionInput {
    /// Which piece of work moved.
    pub work_item_id: OperationId,
    /// Where it was, when it was anywhere.
    pub previous: Option<QueueStatus>,
    /// Where it is now.
    pub current: QueueStatus,
    /// Why, when the move is one that has a why.
    pub reason: Option<CancellationReason>,
}

/// A child has been through more revisions than a record can count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("this child has run out of revisions")]
pub struct GenerationExhaustedError;

/// The former name of [`GenerationExhaustedError`].
pub type GenerationExhausted = GenerationExhaustedError;

/// Appends one autonomous revision to a record nobody has been shown yet.
///
/// Every transition lands under the same revision, which is what makes them
/// one step rather than several: a reader that sees any of them sees all of
/// them. An empty list is not a revision and does not advance anything.
///
/// # Errors
///
/// Returns [`GenerationExhaustedError`] when the revision or the event sequences it
/// would need do not fit, and leaves the record untouched.
pub fn append_revision(
    record: &mut Record,
    transitions: &[TransitionInput],
    timestamp_ms: UnixMillis,
) -> Result<(), GenerationExhaustedError> {
    if transitions.is_empty() {
        return Ok(());
    }
    let revision = record.generation.checked_add(1).ok_or(GenerationExhaustedError)?;
    let transition_count = u64::try_from(transitions.len()).map_err(|_| GenerationExhaustedError)?;
    record
        .next_event_sequence
        .checked_add(transition_count)
        .ok_or(GenerationExhaustedError)?;
    for transition in transitions {
        append_at_revision(record, revision, transition, timestamp_ms)?;
    }
    record.generation = revision;
    record.updated_at_ms = timestamp_ms;
    Ok(())
}

/// Appends one transition under a revision the caller is already building.
///
/// # Errors
///
/// Returns [`GenerationExhaustedError`] when the next event sequence does not fit.
pub fn append_at_revision(
    record: &mut Record,
    revision: u64,
    transition: &TransitionInput,
    timestamp_ms: UnixMillis,
) -> Result<(), GenerationExhaustedError> {
    record.events.push(Event {
        sequence: record.next_event_sequence,
        revision,
        id: transition.work_item_id.clone(),
        timestamp_ms,
        kind: EventKind::WorkTransition {
            work_item_id: transition.work_item_id.clone(),
            previous: transition.previous,
            current: transition.current,
            reason: transition.reason.clone(),
        },
    });
    record.next_event_sequence = record
        .next_event_sequence
        .checked_add(1)
        .ok_or(GenerationExhaustedError)?;
    Ok(())
}

/// What asking a piece of work to change came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApprovalTransition {
    /// The record now says what was asked, and did not before.
    Changed,
    /// The record already said it, so nothing was appended.
    AlreadyInState,
    /// Somebody cancelled the work first, and that stands.
    CancellationWon,
    /// The work is gone, or is somewhere this move does not start from.
    StaleWork,
}

/// Records that a piece of work is waiting for a person.
///
/// # Errors
///
/// Returns [`GenerationExhaustedError`] when the revision does not fit.
pub fn await_approval(
    record: &mut Record,
    work_id: &OperationId,
    timestamp_ms: UnixMillis,
) -> Result<ApprovalTransition, GenerationExhaustedError> {
    move_work(
        record,
        work_id,
        QueueStatus::Running,
        QueueStatus::AwaitingApproval,
        State::AwaitingApproval,
        timestamp_ms,
    )
}

/// Records that a piece of work that was waiting is running again.
///
/// Idempotent by the same reckoning as [`await_approval`]: the caller is a
/// waiter that may be woken more than once for the same answer.
///
/// # Errors
///
/// Returns [`GenerationExhaustedError`] when the revision does not fit.
pub fn resume_approval(
    record: &mut Record,
    work_id: &OperationId,
    timestamp_ms: UnixMillis,
) -> Result<ApprovalTransition, GenerationExhaustedError> {
    move_work(
        record,
        work_id,
        QueueStatus::AwaitingApproval,
        QueueStatus::Running,
        State::Running,
        timestamp_ms,
    )
}

fn move_work(
    record: &mut Record,
    work_id: &OperationId,
    from: QueueStatus,
    to: QueueStatus,
    settles_child_at: State,
    timestamp_ms: UnixMillis,
) -> Result<ApprovalTransition, GenerationExhaustedError> {
    let Some(work) = find_work(&mut record.queue, work_id) else {
        return Ok(ApprovalTransition::StaleWork);
    };
    if work.status == to {
        return Ok(ApprovalTransition::AlreadyInState);
    }
    if work.status == QueueStatus::Cancelled {
        return Ok(ApprovalTransition::CancellationWon);
    }
    if work.status != from {
        return Ok(ApprovalTransition::StaleWork);
    }
    work.status = to;
    record.state = settles_child_at;
    append_revision(
        record,
        &[TransitionInput {
            work_item_id: work_id.clone(),
            previous: Some(from),
            current: to,
            reason: None,
        }],
        timestamp_ms,
    )?;
    Ok(ApprovalTransition::Changed)
}

fn find_work<'queue>(queue: &'queue mut [QueuedMessage], work_id: &OperationId) -> Option<&'queue mut QueuedMessage> {
    queue.iter_mut().find(|work| work.id == *work_id)
}

#[cfg(test)]
mod tests;
