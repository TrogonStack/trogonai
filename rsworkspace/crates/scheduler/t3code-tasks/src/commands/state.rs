//! Replayed state of one task stream.

use std::ops::Deref;

use buffa::{EnumValue, MessageField};
use trogon_decider::{Evolve, StateSnapshot};
use trogonai_proto::t3code_tasks::{
    TaskEventCase, TaskRunStartedSource, TimerStatusKind, state_v1alpha1 as state, v1alpha1,
};

pub use state::task_state::Lifecycle;

use super::TaskRefusalError;
use super::domain::{Occurrence, TaskKey};

/// The task as its recorded events describe it.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct TaskStateView(state::TaskState);

impl TaskStateView {
    pub fn lifecycle(&self) -> Lifecycle {
        self.0
            .lifecycle
            .and_then(|value| value.as_known())
            .unwrap_or(Lifecycle::LIFECYCLE_UNSPECIFIED)
    }

    pub fn is_present(&self) -> bool {
        self.lifecycle() == Lifecycle::LIFECYCLE_PRESENT
    }

    pub fn is_removed(&self) -> bool {
        self.lifecycle() == Lifecycle::LIFECYCLE_REMOVED
    }

    pub fn enabled(&self) -> bool {
        self.0.enabled.unwrap_or_default()
    }

    pub fn timer_revision(&self) -> u64 {
        self.0.timer_revision.unwrap_or_default()
    }

    pub fn enablement_revision(&self) -> u64 {
        self.0.enablement_revision.unwrap_or_default()
    }

    pub fn settled_timer_revision(&self) -> u64 {
        self.0.settled_timer_revision.unwrap_or_default()
    }

    pub fn consumed_sequence(&self) -> u64 {
        self.0.consumed_sequence.unwrap_or_default()
    }

    pub fn run_count(&self) -> u64 {
        self.0.run_count.unwrap_or_default()
    }

    pub fn timer_is_armed(&self) -> bool {
        matches!(
            self.0.timer_status.as_option().and_then(|status| status.kind.as_ref()),
            Some(TimerStatusKind::Armed(_))
        )
    }
}

impl Deref for TaskStateView {
    type Target = state::TaskState;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl From<state::TaskState> for TaskStateView {
    fn from(value: state::TaskState) -> Self {
        Self(value)
    }
}

impl From<TaskStateView> for state::TaskState {
    fn from(value: TaskStateView) -> Self {
        value.0
    }
}

impl AsRef<state::TaskState> for TaskStateView {
    fn as_ref(&self) -> &state::TaskState {
        &self.0
    }
}

impl StateSnapshot for TaskStateView {
    type Payload = state::TaskState;
}

/// A history no valid command could have produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EvolveError {
    #[error("task event carries no event case")]
    MissingEvent,
    #[error("task event is missing {0}")]
    MissingField(&'static str),
    #[error("task was created twice")]
    AlreadyCreated,
    #[error("task was derived by an unknown identity version")]
    UnknownIdentityVersion,
    #[error("task event arrived while the task does not exist")]
    NotPresent,
}

impl Evolve<v1alpha1::TaskEvent> for TaskStateView {
    type Error = EvolveError;

    fn evolve(self, event: &v1alpha1::TaskEvent) -> Result<Self, Self::Error> {
        evolve(self.0, event).map(Self)
    }
}

fn pending() -> MessageField<v1alpha1::TimerStatus, buffa::Inline<v1alpha1::TimerStatus>> {
    MessageField::some(v1alpha1::TimerStatus {
        kind: Some(v1alpha1::timer_status::Pending {}.into()),
    })
}

/// The rule a task id was derived by. Records written before the field existed
/// were derived under V1.
fn recorded_identity_version(
    recorded: Option<&EnumValue<v1alpha1::TaskIdentityVersion>>,
) -> Result<v1alpha1::TaskIdentityVersion, EvolveError> {
    let Some(recorded) = recorded else {
        return Ok(v1alpha1::TaskIdentityVersion::TASK_IDENTITY_VERSION_V1);
    };
    recorded
        .as_known()
        .filter(|version| *version != v1alpha1::TaskIdentityVersion::TASK_IDENTITY_VERSION_UNSPECIFIED)
        .ok_or(EvolveError::UnknownIdentityVersion)
}

fn evolve(mut state: state::TaskState, event: &v1alpha1::TaskEvent) -> Result<state::TaskState, EvolveError> {
    let case = event.event.as_ref().ok_or(EvolveError::MissingEvent)?;
    let lifecycle = TaskStateView(state.clone()).lifecycle();
    if let TaskEventCase::TaskCreated(created) = case {
        if lifecycle != Lifecycle::LIFECYCLE_UNSPECIFIED {
            return Err(EvolveError::AlreadyCreated);
        }
        return Ok(state::TaskState {
            lifecycle: Some(Lifecycle::LIFECYCLE_PRESENT.into()),
            task_id: Some(created.task_id.clone()),
            definition: created.definition.clone(),
            enabled: Some(created.enabled),
            timer_revision: Some(created.timer_revision),
            timer_status: pending(),
            source_task_id: Some(created.source_task_id.clone()),
            identity_version: Some(recorded_identity_version(created.identity_version.as_ref())?.into()),
            ..Default::default()
        });
    }
    if lifecycle != Lifecycle::LIFECYCLE_PRESENT {
        return Err(EvolveError::NotPresent);
    }
    match case {
        TaskEventCase::TaskCreated(_) => return Err(EvolveError::AlreadyCreated),
        TaskEventCase::TaskUpdated(updated) => {
            state.definition = updated.definition.clone();
            if updated.timing_changed {
                state.timer_revision = Some(updated.timer_revision);
                state.consumed_sequence = None;
                state.timer_status = pending();
            }
        }
        TaskEventCase::TaskEnabled(_) | TaskEventCase::TaskDisabled(_) => {
            state.enabled = Some(matches!(case, TaskEventCase::TaskEnabled(_)));
            state.enablement_revision = Some(state.enablement_revision.unwrap_or_default() + 1);
        }
        TaskEventCase::TaskRemoved(_) => {
            state.lifecycle = Some(Lifecycle::LIFECYCLE_REMOVED.into());
            state.definition = MessageField::none();
            state.active_run = MessageField::none();
            state.last_run = MessageField::none();
        }
        TaskEventCase::TaskThreadBound(bound) => {
            state
                .definition
                .as_option_mut()
                .ok_or(EvolveError::MissingField("definition"))?
                .thread_id = Some(bound.thread_id.clone());
        }
        TaskEventCase::TaskRunStarted(started) => {
            let occurrence = match &started.source {
                Some(TaskRunStartedSource::Occurrence(occurrence)) => {
                    state.consumed_sequence = Some(occurrence.sequence);
                    MessageField::some((**occurrence).clone())
                }
                Some(TaskRunStartedSource::Manual(_)) => MessageField::none(),
                None => return Err(EvolveError::MissingField("source")),
            };
            state.run_count = Some(state.run_count.unwrap_or_default() + 1);
            state.active_run = MessageField::some(v1alpha1::TaskRun {
                run_id: started.run_id.clone(),
                occurrence,
                started_at: started.started_at.clone(),
                ..Default::default()
            });
        }
        TaskEventCase::TaskRunFinished(finished) => {
            let mut run = state.active_run.take().ok_or(EvolveError::MissingField("active_run"))?;
            run.outcome = Some(finished.outcome);
            run.finished_at = finished.finished_at.clone();
            run.error = finished.error.clone();
            state.last_run = MessageField::some(run);
        }
        TaskEventCase::TaskOccurrenceSkipped(skipped) => {
            state.consumed_sequence = Some(
                skipped
                    .occurrence
                    .as_option()
                    .ok_or(EvolveError::MissingField("occurrence"))?
                    .sequence,
            );
        }
        TaskEventCase::TaskTimerStatusRecorded(recorded) => {
            if recorded.timer_revision == state.timer_revision.unwrap_or_default() {
                state.timer_status = recorded.status.clone();
                if TaskStateView(state.clone()).timer_is_armed() {
                    state.settled_timer_revision = state.timer_revision;
                }
            }
        }
    }
    Ok(state)
}

pub(super) fn event(case: impl Into<TaskEventCase>) -> v1alpha1::TaskEvent {
    v1alpha1::TaskEvent {
        event: Some(case.into()),
    }
}

impl TaskStateView {
    pub(super) fn require_present(&self) -> Result<(), TaskRefusalError> {
        match self.lifecycle() {
            Lifecycle::LIFECYCLE_PRESENT => Ok(()),
            Lifecycle::LIFECYCLE_REMOVED => Err(TaskRefusalError::Removed),
            Lifecycle::LIFECYCLE_UNSPECIFIED => Err(TaskRefusalError::NotFound),
        }
    }

    /// Whether `occurrence` is one the current timer can still claim.
    pub(super) fn require_unconsumed(&self, key: &TaskKey, occurrence: &Occurrence) -> Result<(), TaskRefusalError> {
        if occurrence.schedule_id != key.schedule_id(self.timer_revision()) {
            return Err(TaskRefusalError::StaleSchedule);
        }
        if occurrence.sequence <= self.consumed_sequence() {
            return Err(TaskRefusalError::OccurrenceConsumed);
        }
        Ok(())
    }
}
