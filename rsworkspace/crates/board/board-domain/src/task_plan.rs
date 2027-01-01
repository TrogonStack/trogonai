//! The idempotency receipt of one task plan.
//!
//! A plan creates several task threads at once and pins their ids to the caller's idempotency
//! key, so a retry with the same key creates the same threads instead of new ones. Each
//! `(board, actor, key)` owns one stream, named by [`plan_id`] inside the board's `task_plan`
//! subject scope. The first [`RecordTaskPlan`] to append `TaskPlanRecorded` wins; every later
//! command for the same key reads that decision: the same request fingerprint gets the recorded
//! thread ids back, and any other fingerprint is refused.

use sha2::{Digest, Sha256};
use trogon_decider::{Active, Decider, Decision, Evolve, StateSnapshot, Terminal, TerminalCheck, WritePrecondition};
use trogonai_board_coordination_proto::tasks::{
    state_v1::TaskPlanStateSnapshot,
    v1::{__buffa::oneof::task_plan_event::Event, TaskPlanEvent, TaskPlanRecorded},
};

/// Names the stream that holds the receipt of `actor`'s plan `key` within a board.
pub fn plan_id(actor: &str, key: &str) -> String {
    let mut hash = Sha256::new();
    for part in ["task-plan.v1", actor, key] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    hex::encode(hash.finalize())
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PlanError {
    #[error("plan idempotency key reused for a different plan")]
    KeyConflict,
    #[error("invalid task plan receipt")]
    Invalid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskPlanOutcome {
    Recorded,
}

/// The recorded receipt for one plan key, if any.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskPlanState(TaskPlanStateSnapshot);

impl TaskPlanState {
    pub fn recorded(&self) -> Option<&TaskPlanRecorded> {
        self.0.recorded.as_option()
    }

    pub fn into_recorded(self) -> Option<TaskPlanRecorded> {
        self.0.recorded.into_option()
    }
}

fn validate_receipt(receipt: &TaskPlanRecorded) -> Result<(), PlanError> {
    let mut seen = std::collections::BTreeSet::new();
    if receipt.actor.is_empty()
        || receipt.key.trim().is_empty()
        || receipt.fingerprint.len() != 32
        || receipt.threads.is_empty()
        || !receipt.threads.iter().all(|thread| seen.insert(thread.as_str()))
    {
        return Err(PlanError::Invalid);
    }
    Ok(())
}

impl TryFrom<TaskPlanStateSnapshot> for TaskPlanState {
    type Error = PlanError;

    fn try_from(value: TaskPlanStateSnapshot) -> Result<Self, Self::Error> {
        if let Some(receipt) = value.recorded.as_option() {
            validate_receipt(receipt)?;
        }
        Ok(Self(value))
    }
}

impl AsRef<TaskPlanStateSnapshot> for TaskPlanState {
    fn as_ref(&self) -> &TaskPlanStateSnapshot {
        &self.0
    }
}

impl StateSnapshot for TaskPlanState {
    type Payload = TaskPlanStateSnapshot;
}

impl Evolve<TaskPlanEvent> for TaskPlanState {
    type Error = PlanError;

    fn evolve(self, event: &TaskPlanEvent) -> Result<Self, PlanError> {
        let mut state = self;
        match event.event.as_ref().ok_or(PlanError::Invalid)? {
            Event::Recorded(recorded) => {
                if state.recorded().is_some() {
                    return Err(PlanError::Invalid);
                }
                validate_receipt(recorded)?;
                state.0.recorded = Some(recorded.as_ref().clone()).into();
                Ok(state)
            }
        }
    }
}

impl Terminal for TaskPlanState {
    type Outcome = TaskPlanOutcome;

    fn terminal_outcome(state: TerminalCheck<Self>) -> Option<Self::Outcome> {
        state.recorded().map(|_| TaskPlanOutcome::Recorded)
    }
}

/// Records `receipt` as the plan for its actor and key, unless the key already holds one.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordTaskPlan {
    pub plan_id: String,
    pub receipt: TaskPlanRecorded,
}

impl RecordTaskPlan {
    /// Resolve a retry against the winning receipt before returning its thread ids.
    pub fn resolve(&self, recorded: TaskPlanRecorded) -> Result<Vec<String>, PlanError> {
        if recorded.actor != self.receipt.actor
            || recorded.key != self.receipt.key
            || self.plan_id != plan_id(&recorded.actor, &recorded.key)
        {
            return Err(PlanError::Invalid);
        }
        if recorded.fingerprint != self.receipt.fingerprint {
            return Err(PlanError::KeyConflict);
        }
        Ok(recorded.threads)
    }

    pub fn new(receipt: TaskPlanRecorded) -> Self {
        Self {
            plan_id: plan_id(&receipt.actor, &receipt.key),
            receipt,
        }
    }
}

impl Decider for RecordTaskPlan {
    type StreamId = str;
    type State = TaskPlanState;
    type Event = TaskPlanEvent;
    type DecideError = PlanError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.plan_id
    }

    fn decide(_: Active<TaskPlanState>, command: &Self) -> Result<Decision<Self>, PlanError> {
        let receipt = &command.receipt;
        if command.plan_id != plan_id(&receipt.actor, &receipt.key) {
            return Err(PlanError::Invalid);
        }
        validate_receipt(receipt)?;
        Ok(Decision::event(TaskPlanEvent {
            event: Some(receipt.clone().into()),
        }))
    }
}

#[cfg(test)]
mod tests;
