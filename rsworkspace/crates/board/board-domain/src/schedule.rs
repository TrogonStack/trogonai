use crate::{
    board::{ChannelPath, GrantScope, Principal},
    thread::{ActorProfile, Content, Labels},
    watcher::Owner,
};
use serde::{Deserialize, Serialize};
use std::{
    num::{NonZeroU32, NonZeroU64},
    time::Duration,
};
use trogon_decider::{Active, Decider, Decision, Evolve, Terminal, TerminalCheck, WritePrecondition};
use trogon_decider_runtime::EventIdentity;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleTarget {
    Post { channel: ChannelPath },
    Reply { thread: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleSpec {
    pub first_at_ms: u64,
    pub every_ms: Option<NonZeroU64>,
    pub times: Option<NonZeroU32>,
    pub until_ms: Option<u64>,
    pub target: ScheduleTarget,
    pub content: Content,
    #[serde(default)]
    pub labels: Labels,
}

impl ScheduleSpec {
    fn due_at(&self, delivered: u64) -> Option<u64> {
        if delivered == 0 {
            return Some(self.first_at_ms);
        }
        let elapsed = self.every_ms?.get().checked_mul(delivered)?;
        let next = self.first_at_ms.checked_add(elapsed)?;
        (next < 1 << 48
            && self.until_ms.is_none_or(|end| next <= end)
            && self.times.is_none_or(|times| delivered < u64::from(times.get())))
        .then_some(next)
    }

    pub fn validate(&self) -> Result<(), ScheduleError> {
        if self.first_at_ms >= 1 << 48
            || self.until_ms.is_some_and(|end| end < self.first_at_ms)
            || (self.every_ms.is_none() && self.times.is_some_and(|n| n.get() > 1))
        {
            return Err(ScheduleError::InvalidTiming);
        }
        if let Some(every) = self.every_ms {
            trogon_scheduler_domain::domain::Schedule::every(Duration::from_millis(every.get()))
                .map_err(|_| ScheduleError::InvalidTiming)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ScheduleStatus {
    Pending { due_at_ms: u64 },
    Delivering { due_at_ms: u64 },
    Finished,
    Canceled,
    AccessRevoked,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VercelSchedule {
    pub no_sync: bool,
    pub author_profile: Option<ActorProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<GrantScope>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleCancellation {
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<Principal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_repository_id: Option<String>,
    pub reason: ScheduleCancellationReason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleCancellationReason {
    Canceled,
    ThreadDeleted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleView {
    pub id: String,
    pub channel: ChannelPath,
    pub owner: Owner,
    pub spec: ScheduleSpec,
    pub delivered: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vercel: Option<VercelSchedule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancellation: Option<ScheduleCancellation>,
    pub status: ScheduleStatus,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScheduleEvent {
    Created {
        id: String,
        channel: ChannelPath,
        owner: Owner,
        spec: Box<ScheduleSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        vercel: Option<Box<VercelSchedule>>,
    },
    Started {
        due_at_ms: u64,
    },
    Delivered {
        due_at_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
    },
    Canceled,
    VercelCanceled(ScheduleCancellation),
    AccessRevoked,
}

impl ScheduleEvent {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Created { .. } => "schedule.created",
            Self::Started { .. } => "schedule.started",
            Self::Delivered { .. } => "schedule.delivered",
            Self::Canceled | Self::VercelCanceled(_) => "schedule.canceled",
            Self::AccessRevoked => "schedule.access_revoked",
        }
    }
}
impl EventIdentity for ScheduleEvent {}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ScheduleError {
    #[error("invalid schedule timing")]
    InvalidTiming,
    #[error("schedule id does not match its stream")]
    IdMismatch,
    #[error("schedule already exists")]
    Exists,
    #[error("schedule not found")]
    Missing,
    #[error("schedule occurrence is no longer active")]
    Inactive,
    #[error("cannot cancel an occurrence while it is being delivered")]
    InFlight,
}

#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Option<ScheduleView>")]
pub struct ScheduleState(Option<ScheduleView>);

impl ScheduleState {
    pub fn view(&self) -> Option<&ScheduleView> {
        self.0.as_ref()
    }

    pub fn into_view(self) -> Option<ScheduleView> {
        self.0
    }

    fn check(&self, event: &ScheduleEvent) -> Result<(), ScheduleError> {
        match (self.view().map(|view| &view.status), event) {
            (None, ScheduleEvent::Created { .. }) => Ok(()),
            (None, _) => Err(ScheduleError::Missing),
            (_, ScheduleEvent::Created { .. }) => Err(ScheduleError::Exists),
            (Some(ScheduleStatus::Pending { due_at_ms }), ScheduleEvent::Started { due_at_ms: requested })
            | (
                Some(ScheduleStatus::Delivering { due_at_ms }),
                ScheduleEvent::Delivered {
                    due_at_ms: requested, ..
                },
            ) if due_at_ms == requested => Ok(()),
            (Some(ScheduleStatus::Pending { .. }), ScheduleEvent::Canceled | ScheduleEvent::VercelCanceled(_)) => {
                Ok(())
            }
            (Some(ScheduleStatus::Delivering { .. }), ScheduleEvent::VercelCanceled(cancellation))
                if cancellation.reason == ScheduleCancellationReason::ThreadDeleted =>
            {
                Ok(())
            }
            (Some(ScheduleStatus::Delivering { .. }), ScheduleEvent::Canceled | ScheduleEvent::VercelCanceled(_)) => {
                Err(ScheduleError::InFlight)
            }
            (
                Some(ScheduleStatus::Delivering { .. } | ScheduleStatus::Pending { .. }),
                ScheduleEvent::AccessRevoked,
            ) => Ok(()),
            _ => Err(ScheduleError::Inactive),
        }
    }
}

impl TryFrom<Option<ScheduleView>> for ScheduleState {
    type Error = ScheduleError;

    fn try_from(value: Option<ScheduleView>) -> Result<Self, Self::Error> {
        let Some(view) = value else {
            return Ok(Self::default());
        };
        view.spec.validate()?;
        if view.delivered > 0 && view.spec.due_at(view.delivered - 1).is_none() {
            return Err(ScheduleError::InvalidTiming);
        }
        let next = view.spec.due_at(view.delivered);
        let valid = match view.status {
            ScheduleStatus::Pending { due_at_ms } | ScheduleStatus::Delivering { due_at_ms } => next == Some(due_at_ms),
            ScheduleStatus::Finished => next.is_none(),
            ScheduleStatus::Canceled | ScheduleStatus::AccessRevoked => next.is_some(),
        };
        if !valid {
            return Err(ScheduleError::InvalidTiming);
        }
        Ok(Self(Some(view)))
    }
}

impl Evolve<ScheduleEvent> for ScheduleState {
    type Error = ScheduleError;
    fn evolve(self, event: &ScheduleEvent) -> Result<Self, ScheduleError> {
        self.check(event)?;
        let mut state = self;
        if let ScheduleEvent::Created {
            id,
            channel,
            owner,
            spec,
            vercel,
        } = event
        {
            spec.validate()?;
            return Ok(Self(Some(ScheduleView {
                id: id.clone(),
                channel: channel.clone(),
                owner: owner.clone(),
                delivered: 0,
                last_message: None,
                vercel: vercel.as_deref().cloned(),
                cancellation: None,
                status: ScheduleStatus::Pending {
                    due_at_ms: spec.first_at_ms,
                },
                spec: (**spec).clone(),
            })));
        }
        let view = state.0.as_mut().ok_or(ScheduleError::Missing)?;
        view.status = match event {
            ScheduleEvent::Started { due_at_ms } => ScheduleStatus::Delivering { due_at_ms: *due_at_ms },
            ScheduleEvent::Delivered { message_id, .. } => {
                view.delivered = view.delivered.checked_add(1).ok_or(ScheduleError::InvalidTiming)?;
                view.last_message.clone_from(message_id);
                view.spec
                    .due_at(view.delivered)
                    .map_or(ScheduleStatus::Finished, |due_at_ms| ScheduleStatus::Pending {
                        due_at_ms,
                    })
            }
            ScheduleEvent::Canceled => ScheduleStatus::Canceled,
            ScheduleEvent::VercelCanceled(cancellation) => {
                view.cancellation = Some(cancellation.clone());
                ScheduleStatus::Canceled
            }
            ScheduleEvent::AccessRevoked => ScheduleStatus::AccessRevoked,
            ScheduleEvent::Created { .. } => return Err(ScheduleError::Exists),
        };
        Ok(state)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoardScheduleTerminalReason {
    Finished,
    Canceled,
    AccessRevoked,
}

impl Terminal for ScheduleState {
    type Reason = BoardScheduleTerminalReason;

    fn terminal_reason(state: TerminalCheck<Self>) -> Option<Self::Reason> {
        match state.0.as_ref()?.status {
            ScheduleStatus::Finished => Some(BoardScheduleTerminalReason::Finished),
            ScheduleStatus::Canceled => Some(BoardScheduleTerminalReason::Canceled),
            ScheduleStatus::AccessRevoked => Some(BoardScheduleTerminalReason::AccessRevoked),
            ScheduleStatus::Pending { .. } | ScheduleStatus::Delivering { .. } => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScheduleCommand {
    id: String,
    event: ScheduleEvent,
}

impl ScheduleCommand {
    pub fn new(id: String, event: ScheduleEvent) -> Result<Self, ScheduleError> {
        if let ScheduleEvent::Created {
            id: created_id, spec, ..
        } = &event
        {
            if *created_id != id {
                return Err(ScheduleError::IdMismatch);
            }
            spec.validate()?;
        }
        Ok(Self { id, event })
    }
}

impl Decider for ScheduleCommand {
    type StreamId = str;
    type Event = ScheduleEvent;
    type State = ScheduleState;
    type DecideError = ScheduleError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &str {
        &self.id
    }
    fn decide(state: Active<Self::State>, cmd: &Self) -> Result<Decision<Self>, ScheduleError> {
        state.check(&cmd.event)?;
        Ok(Decision::event(cmd.event.clone()))
    }
}

mod proto;
#[cfg(test)]
mod tests;

pub use proto::{ScheduleEventDecodeError, ScheduleProtoError, ScheduleSnapshotDecodeError};
