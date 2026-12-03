use crate::{
    board::{ChannelPath, GrantScope},
    thread::{ActorProfile, Content, Labels},
    watcher::Owner,
};
use serde::{Deserialize, Serialize};
use std::{
    convert::Infallible,
    num::{NonZeroU32, NonZeroU64},
    time::Duration,
};
use trogon_decider::{
    Decider, Decision, EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, Evolve, WritePrecondition,
};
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
impl EventType for ScheduleEvent {
    type Error = Infallible;
    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(self.kind())
    }
}
impl EventEncode for ScheduleEvent {
    type Error = serde_json::Error;
    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self)
    }
}
impl EventDecode for ScheduleEvent {
    type Error = serde_json::Error;
    fn decode(data: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        if !matches!(
            data.event_type,
            "schedule.created"
                | "schedule.started"
                | "schedule.delivered"
                | "schedule.canceled"
                | "schedule.access_revoked"
        ) {
            return Ok(EventDecodeOutcome::Skipped);
        }
        let event: Self = serde_json::from_slice(data.payload)?;
        if event.kind() != data.event_type {
            return Err(serde::de::Error::custom("schedule event type mismatch"));
        }
        Ok(EventDecodeOutcome::Decoded(event))
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ScheduleError {
    #[error("invalid schedule timing")]
    InvalidTiming,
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
pub struct ScheduleState(pub Option<ScheduleView>);
impl Evolve<ScheduleEvent> for ScheduleState {
    type Error = ScheduleError;
    fn evolve(mut self, event: &ScheduleEvent) -> Result<Self, ScheduleError> {
        if let ScheduleEvent::Created {
            id,
            channel,
            owner,
            spec,
            vercel,
        } = event
        {
            if self.0.is_some() {
                return Err(ScheduleError::Exists);
            }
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
        let view = self.0.as_mut().ok_or(ScheduleError::Missing)?;
        view.status = match (&view.status, event) {
            (ScheduleStatus::Pending { due_at_ms }, ScheduleEvent::Started { due_at_ms: requested })
                if due_at_ms == requested =>
            {
                ScheduleStatus::Delivering { due_at_ms: *due_at_ms }
            }
            (
                ScheduleStatus::Delivering { due_at_ms },
                ScheduleEvent::Delivered {
                    due_at_ms: requested,
                    message_id,
                },
            ) if due_at_ms == requested => {
                view.delivered = view.delivered.checked_add(1).ok_or(ScheduleError::InvalidTiming)?;
                view.last_message.clone_from(message_id);
                let next = view
                    .spec
                    .every_ms
                    .and_then(|interval| due_at_ms.checked_add(interval.get()))
                    .filter(|next| {
                        *next < 1 << 48
                            && view.spec.until_ms.is_none_or(|end| *next <= end)
                            && view
                                .spec
                                .times
                                .is_none_or(|times| view.delivered < u64::from(times.get()))
                    });
                next.map_or(ScheduleStatus::Finished, |due_at_ms| ScheduleStatus::Pending {
                    due_at_ms,
                })
            }
            (ScheduleStatus::Pending { .. }, ScheduleEvent::Canceled) => ScheduleStatus::Canceled,
            (ScheduleStatus::Pending { .. }, ScheduleEvent::VercelCanceled(cancellation)) => {
                view.cancellation = Some(cancellation.clone());
                ScheduleStatus::Canceled
            }
            (ScheduleStatus::Delivering { .. }, ScheduleEvent::VercelCanceled(cancellation))
                if cancellation.reason == ScheduleCancellationReason::ThreadDeleted =>
            {
                view.cancellation = Some(cancellation.clone());
                ScheduleStatus::Canceled
            }
            (ScheduleStatus::Delivering { .. }, ScheduleEvent::Canceled | ScheduleEvent::VercelCanceled(_)) => {
                return Err(ScheduleError::InFlight);
            }
            (ScheduleStatus::Delivering { .. } | ScheduleStatus::Pending { .. }, ScheduleEvent::AccessRevoked) => {
                ScheduleStatus::AccessRevoked
            }
            _ => return Err(ScheduleError::Inactive),
        };
        Ok(self)
    }
}

#[derive(Debug, Clone)]
pub struct ScheduleCommand {
    pub id: String,
    pub event: ScheduleEvent,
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
    fn decide(state: &Self::State, cmd: &Self) -> Result<Decision<Self>, ScheduleError> {
        state.clone().evolve(&cmd.event)?;
        Ok(Decision::event(cmd.event.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::Principal;

    fn scheduled() -> ScheduleState {
        let channel: ChannelPath = "ops".parse().unwrap();
        let spec = ScheduleSpec {
            first_at_ms: 100,
            every_ms: NonZeroU64::new(10),
            times: None,
            until_ms: Some(110),
            target: ScheduleTarget::Post {
                channel: channel.clone(),
            },
            content: Default::default(),
            labels: Default::default(),
        };
        let owner = Owner {
            github: None,
            principal: Principal::Person("ada".to_owned().try_into().unwrap()),
            profile: None,
            delegated_cap: None,
            delegated_until: None,
        };
        ScheduleState::default()
            .evolve(&ScheduleEvent::Created {
                id: "schedule".into(),
                channel,
                spec: Box::new(spec),
                owner,
                vercel: None,
            })
            .unwrap()
    }
    #[test]
    fn interval_includes_the_until_deadline_and_rejects_duplicate_completions() {
        let first = scheduled().evolve(&ScheduleEvent::Started { due_at_ms: 100 }).unwrap();
        assert_eq!(
            first.clone().evolve(&ScheduleEvent::Canceled),
            Err(ScheduleError::InFlight)
        );
        let next = first
            .evolve(&ScheduleEvent::Delivered {
                due_at_ms: 100,
                message_id: None,
            })
            .unwrap();
        assert_eq!(
            next.clone().evolve(&ScheduleEvent::Delivered {
                due_at_ms: 100,
                message_id: None
            }),
            Err(ScheduleError::Inactive)
        );
        let finished = next
            .evolve(&ScheduleEvent::Started { due_at_ms: 110 })
            .unwrap()
            .evolve(&ScheduleEvent::Delivered {
                due_at_ms: 110,
                message_id: None,
            })
            .unwrap()
            .0
            .unwrap();
        assert_eq!(finished.status, ScheduleStatus::Finished);
        assert_eq!(finished.delivered, 2);
    }
    #[test]
    fn canceled_or_revoked_schedules_never_start_an_occurrence() {
        for terminal in [ScheduleEvent::Canceled, ScheduleEvent::AccessRevoked] {
            let state = scheduled().evolve(&terminal).unwrap();
            assert_eq!(
                state.evolve(&ScheduleEvent::Started { due_at_ms: 100 }),
                Err(ScheduleError::Inactive)
            );
        }
    }
}
