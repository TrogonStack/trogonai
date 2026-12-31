//! Replayed state of one task stream.

use std::ops::Deref;

use buffa::{EnumValue, MessageField};
use trogon_decider::{Evolve, StateSnapshot, Terminal};
use trogonai_t3code_tasks_proto::{
    TaskEventCase, TaskRunStartedSource, TimerStatusKind, state_v1alpha1 as state, v1alpha1,
};

pub use state::task_state::Lifecycle;

use super::TaskRefusalError;
use super::domain::{DefinitionError, Occurrence, RunId, SourceTaskId, TaskDefinition, TaskId, TaskKey, Trigger};

/// The task as its recorded events describe it.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
#[serde(transparent)]
pub struct TaskStateView(state::TaskState, #[serde(skip)] Option<Trigger>);

impl<'de> serde::Deserialize<'de> for TaskStateView {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let payload = state::TaskState::deserialize(deserializer)?;
        Self::try_from(payload).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskOutcome {
    Removed,
}

impl Terminal for TaskStateView {
    type Outcome = TaskOutcome;

    fn terminal_outcome(&self) -> Option<&Self::Outcome> {
        match self.lifecycle() {
            Lifecycle::LIFECYCLE_REMOVED => Some(&TaskOutcome::Removed),
            Lifecycle::LIFECYCLE_UNSPECIFIED | Lifecycle::LIFECYCLE_PRESENT => None,
        }
    }
}

impl TaskStateView {
    pub fn lifecycle(&self) -> Lifecycle {
        self.0
            .lifecycle
            .and_then(|value| value.as_known())
            .unwrap_or(Lifecycle::LIFECYCLE_UNSPECIFIED)
    }

    pub(crate) fn trigger(&self) -> Option<&Trigger> {
        self.1.as_ref()
    }

    pub fn is_present(&self) -> bool {
        self.lifecycle() == Lifecycle::LIFECYCLE_PRESENT
    }

    pub fn is_removed(&self) -> bool {
        self.terminal_outcome() == Some(&TaskOutcome::Removed)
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

impl TryFrom<state::TaskState> for TaskStateView {
    type Error = EvolveError;

    fn try_from(value: state::TaskState) -> Result<Self, Self::Error> {
        if value == state::TaskState::default() {
            return Ok(Self::default());
        }
        let task = TaskId::parse(value.task_id.as_deref().ok_or(EvolveError::MissingField("task_id"))?)
            .map_err(|_| EvolveError::InvalidField("task_id"))?;
        SourceTaskId::parse_for(
            value
                .source_task_id
                .as_deref()
                .ok_or(EvolveError::MissingField("source_task_id"))?,
            &task,
        )
        .map_err(|_| EvolveError::InvalidField("source_task_id"))?;
        if value.enabled.is_none() {
            return Err(EvolveError::MissingField("enabled"));
        }
        if matches!(value.timer_revision, None | Some(0 | u64::MAX)) {
            return Err(EvolveError::InvalidField("timer_revision"));
        }
        if value
            .timer_status
            .as_option()
            .and_then(|status| status.kind.as_ref())
            .is_none()
        {
            return Err(EvolveError::MissingField("timer_status"));
        }
        let trigger = match value.lifecycle.and_then(|lifecycle| lifecycle.as_known()) {
            Some(Lifecycle::LIFECYCLE_PRESENT) => {
                for run in [value.active_run.as_option(), value.last_run.as_option()]
                    .into_iter()
                    .flatten()
                {
                    RunId::parse(&run.run_id).map_err(|_| EvolveError::InvalidField("run_id"))?;
                }
                Some(TaskDefinition::try_from(value.definition.as_option())?.trigger)
            }
            Some(Lifecycle::LIFECYCLE_REMOVED)
                if !value.definition.is_set() && !value.active_run.is_set() && !value.last_run.is_set() =>
            {
                None
            }
            _ => return Err(EvolveError::InvalidField("lifecycle")),
        };
        Ok(Self(value, trigger))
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
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EvolveError {
    #[error("invalid task field {0}")]
    InvalidField(&'static str),
    #[error(transparent)]
    Definition(#[from] DefinitionError),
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
        evolve(self, event)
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

fn evolve(current: TaskStateView, event: &v1alpha1::TaskEvent) -> Result<TaskStateView, EvolveError> {
    let case = event.event.as_ref().ok_or(EvolveError::MissingEvent)?;
    let lifecycle = current.lifecycle();
    let TaskStateView(mut state, mut trigger) = current;
    if let TaskEventCase::TaskCreated(created) = case {
        if lifecycle != Lifecycle::LIFECYCLE_UNSPECIFIED {
            return Err(EvolveError::AlreadyCreated);
        }
        return TaskStateView::try_from(state::TaskState {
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
            trigger = Some(TaskDefinition::try_from(updated.definition.as_option())?.trigger);
            state.definition = updated.definition.clone();
            if updated.timing_changed {
                if !(1..u64::MAX).contains(&updated.timer_revision) {
                    return Err(EvolveError::InvalidField("timer_revision"));
                }
                state.timer_revision = Some(updated.timer_revision);
                state.consumed_sequence = None;
                state.timer_status = pending();
            }
        }
        TaskEventCase::TaskEnabled(_) | TaskEventCase::TaskDisabled(_) => {
            state.enabled = Some(matches!(case, TaskEventCase::TaskEnabled(_)));
            state.enablement_revision = Some(
                state
                    .enablement_revision
                    .unwrap_or_default()
                    .checked_add(1)
                    .ok_or(EvolveError::InvalidField("enablement_revision"))?,
            );
        }
        TaskEventCase::TaskRemoved(_) => {
            state.lifecycle = Some(Lifecycle::LIFECYCLE_REMOVED.into());
            trigger = None;
            state.definition = MessageField::none();
            state.active_run = MessageField::none();
            state.last_run = MessageField::none();
        }
        TaskEventCase::TaskThreadBound(bound) => {
            super::domain::ThreadId::parse(&bound.thread_id).map_err(|_| EvolveError::InvalidField("thread_id"))?;
            state
                .definition
                .as_option_mut()
                .ok_or(EvolveError::MissingField("definition"))?
                .thread_id = Some(bound.thread_id.clone());
        }
        TaskEventCase::TaskRunStarted(started) => {
            RunId::parse(&started.run_id).map_err(|_| EvolveError::InvalidField("run_id"))?;
            if state.active_run.is_set() {
                return Err(EvolveError::InvalidField("active_run"));
            }
            let occurrence = match &started.source {
                Some(TaskRunStartedSource::Occurrence(occurrence)) => {
                    state.consumed_sequence = Some(occurrence.sequence);
                    MessageField::some((**occurrence).clone())
                }
                Some(TaskRunStartedSource::Manual(_)) => MessageField::none(),
                None => return Err(EvolveError::MissingField("source")),
            };
            state.run_count = Some(
                state
                    .run_count
                    .unwrap_or_default()
                    .checked_add(1)
                    .ok_or(EvolveError::InvalidField("run_count"))?,
            );
            state.active_run = MessageField::some(v1alpha1::TaskRun {
                run_id: started.run_id.clone(),
                occurrence,
                started_at: started.started_at.clone(),
                ..Default::default()
            });
        }
        TaskEventCase::TaskRunFinished(finished) => {
            let mut run = state.active_run.take().ok_or(EvolveError::MissingField("active_run"))?;
            if run.run_id != finished.run_id {
                return Err(EvolveError::InvalidField("run_id"));
            }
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
                let kind = recorded
                    .status
                    .as_option()
                    .and_then(|status| status.kind.as_ref())
                    .ok_or(EvolveError::MissingField("timer_status"))?;
                state.timer_status = recorded.status.clone();
                if matches!(kind, TimerStatusKind::Armed(_)) {
                    state.settled_timer_revision = state.timer_revision;
                }
            }
        }
    }
    Ok(TaskStateView(state, trigger))
}

pub(super) fn event(case: impl Into<TaskEventCase>) -> v1alpha1::TaskEvent {
    v1alpha1::TaskEvent {
        event: Some(case.into()),
    }
}

impl TaskStateView {
    pub(super) fn require_present(&self) -> Result<(), TaskRefusalError> {
        self.is_present().then_some(()).ok_or(TaskRefusalError::NotFound)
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
