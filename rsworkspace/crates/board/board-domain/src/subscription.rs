//! Thread subscription aggregate: one event stream per principal, profile and thread.
//!
//! The stream's expected version serializes racing subscribe and unsubscribe requests, so the
//! notification floor is always the position recorded by the latest subscription.
use std::convert::Infallible;
use trogon_decider::{Decider, Decision, Evolve, StateSnapshot, WritePrecondition};
use trogon_decider_runtime::{
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName,
};
use trogonai_proto::board::subscriptions::{
    SubscriptionEventCase, SubscriptionStateSnapshotPayloadError, state_v1, v1,
};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SubscriptionError {
    /// The subscriber is already subscribed. Callers treat this as a successful no-op.
    #[error("already subscribed")]
    AlreadySubscribed,
    /// The subscriber is not subscribed. Callers treat this as a successful no-op.
    #[error("not subscribed")]
    NotSubscribed,
    /// The stream already has history, so a legacy record is never imported over it.
    #[error("subscription history already exists")]
    AlreadyImported,
    #[error("invalid {0}")]
    Invalid(&'static str),
}

/// Current subscription rebuilt from one subscription's event stream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubscriptionState {
    position: Option<u64>,
    initialized: bool,
}

impl SubscriptionState {
    /// Board stream position after which notifications start, when subscribed.
    pub fn position(&self) -> Option<u64> {
        self.position
    }

    /// True once the subscription stream recorded any event.
    pub fn initialized(&self) -> bool {
        self.initialized
    }
}

impl Evolve<v1::SubscriptionEvent> for SubscriptionState {
    type Error = SubscriptionError;

    fn evolve(mut self, event: &v1::SubscriptionEvent) -> Result<Self, Self::Error> {
        self.initialized = true;
        match event
            .event
            .as_ref()
            .ok_or(SubscriptionError::Invalid("subscription event"))?
        {
            SubscriptionEventCase::Subscribed(subscribed) => {
                if self.position.is_some() {
                    return Err(SubscriptionError::AlreadySubscribed);
                }
                self.position = Some(subscribed.position);
            }
            SubscriptionEventCase::Unsubscribed(_) => {
                if self.position.take().is_none() {
                    return Err(SubscriptionError::NotSubscribed);
                }
            }
        }
        Ok(self)
    }
}

/// Subscribes with notifications starting after `position`. `imported` marks a subscription
/// copied from a legacy record, which only lands on an empty stream.
#[derive(Clone, Debug)]
pub struct Subscribe {
    pub subscription: String,
    pub position: u64,
    pub imported: bool,
}

impl Decider for Subscribe {
    type StreamId = str;
    type State = SubscriptionState;
    type Event = v1::SubscriptionEvent;
    type DecideError = SubscriptionError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.subscription
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if command.imported && state.initialized {
            return Err(SubscriptionError::AlreadyImported);
        }
        if state.position.is_some() {
            return Err(SubscriptionError::AlreadySubscribed);
        }
        Ok(Decision::event(v1::SubscriptionEvent {
            event: Some(SubscriptionEventCase::Subscribed(Box::new(v1::ThreadSubscribed {
                position: command.position,
                imported: command.imported,
            }))),
        }))
    }
}

/// Stops notifications for the subscription.
#[derive(Clone, Debug)]
pub struct Unsubscribe {
    pub subscription: String,
}

impl Decider for Unsubscribe {
    type StreamId = str;
    type State = SubscriptionState;
    type Event = v1::SubscriptionEvent;
    type DecideError = SubscriptionError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.subscription
    }

    fn decide(state: &Self::State, _: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.position.is_none() {
            return Err(SubscriptionError::NotSubscribed);
        }
        Ok(Decision::event(v1::SubscriptionEvent {
            event: Some(SubscriptionEventCase::Unsubscribed(Box::default())),
        }))
    }
}

impl StateSnapshot for SubscriptionState {
    type Payload = Self;
}

impl AsRef<Self> for SubscriptionState {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for SubscriptionState {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        <state_v1::SubscriptionStateSnapshot as SnapshotType>::snapshot_type()
    }
}

impl SnapshotPayloadEncode for SubscriptionState {
    type Error = Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        <state_v1::SubscriptionStateSnapshot as SnapshotPayloadEncode>::encode(&state_v1::SubscriptionStateSnapshot {
            position: self.position,
            initialized: self.initialized,
        })
    }
}

impl SnapshotPayloadDecode for SubscriptionState {
    type Error = SubscriptionStateSnapshotPayloadError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        let snapshot = <state_v1::SubscriptionStateSnapshot as SnapshotPayloadDecode>::decode(payload)?;
        Ok(Self {
            position: snapshot.position,
            initialized: snapshot.initialized,
        })
    }
}

#[cfg(test)]
mod tests;
