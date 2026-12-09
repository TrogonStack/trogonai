//! Event-sourced inbound Slack reply queue of one Board thread.
//!
//! Each Board thread that is linked to a Slack thread owns one stream. A reply
//! is recorded once by its Slack origin, imported by a process manager, and
//! then settled exactly once.

use buffa::Message as _;
use trogon_decider::{Decider, Decision, Evolve, WritePrecondition};
use trogon_decider_runtime::{
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName,
};

use crate::thread::SlackImportOrigin;
pub use constants::{MAX_PENDING_PER_THREAD, MAX_THREAD_QUEUE_BYTES, SLACK_INBOUND_STREAM_PREFIX};
pub use trogonai_proto::board::slack_inbound::{
    SlackInboundEventCase, SlackInboundStateSnapshotPayloadError, state_v1, v1,
};
pub use v1::{ReplyReceived, ReplySettled, SettleOutcome, SlackInboundEvent, SlackReply};

mod constants;

/// Stream id of one Board thread's inbound Slack reply queue.
pub fn slack_inbound_stream_id(board: &str, thread: &str) -> String {
    format!("{SLACK_INBOUND_STREAM_PREFIX}.{board}.{thread}")
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SlackInboundError {
    #[error("the Slack reply is already recorded")]
    AlreadyRecorded,
    #[error("the Slack reply is already settled")]
    AlreadySettled,
    #[error("the Board Slack reply queue is full")]
    Full,
    #[error("the Slack reply is not queued")]
    Unknown,
    #[error("the Slack reply id is already used by another reply")]
    DuplicateId,
    #[error("invalid Slack inbound {0}")]
    Invalid(&'static str),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SlackInboundState(pub state_v1::SlackInboundStateSnapshot);

impl SlackInboundState {
    /// Replies waiting for import, oldest first.
    pub fn pending(&self) -> &[ReplyReceived] {
        &self.0.pending
    }

    /// Whether a reply with this Slack origin was ever recorded.
    pub fn is_recorded(&self, key: &str, origin: &SlackImportOrigin) -> bool {
        self.0
            .pending
            .iter()
            .any(|item| reply_origin(item).is_some_and(|(k, o)| k == key && o == origin))
            || self
                .0
                .settled
                .iter()
                .any(|item| item.key == key && item.origin.as_option() == Some(origin))
    }

    /// How a reply left the queue, when it already did.
    pub fn settled(&self, id: &str) -> Option<SettleOutcome> {
        self.0
            .settled
            .iter()
            .find(|item| item.id == id)
            .and_then(|item| item.outcome.as_known())
    }

    fn has_id(&self, id: &str) -> bool {
        self.0.pending.iter().any(|item| item.id == id) || self.0.settled.iter().any(|item| item.id == id)
    }

    fn pending_bytes(&self) -> usize {
        self.0.pending.iter().map(|item| item.encode_to_vec().len()).sum()
    }
}

fn reply_origin(item: &ReplyReceived) -> Option<(&str, &SlackImportOrigin)> {
    let reply = item.reply.as_option()?;
    Some((reply.key.as_str(), reply.origin.as_option()?))
}

fn validate_received(item: &ReplyReceived) -> Result<(&str, &SlackImportOrigin), SlackInboundError> {
    if item.id.is_empty() || item.owner.as_option().is_none() || item.channel.as_option().is_none() {
        return Err(SlackInboundError::Invalid("reply identity"));
    }
    reply_origin(item)
        .filter(|(key, origin)| !key.is_empty() && !origin.message.is_empty())
        .ok_or(SlackInboundError::Invalid("reply origin"))
}

impl From<state_v1::SlackInboundStateSnapshot> for SlackInboundState {
    fn from(value: state_v1::SlackInboundStateSnapshot) -> Self {
        Self(value)
    }
}

impl From<SlackInboundState> for state_v1::SlackInboundStateSnapshot {
    fn from(value: SlackInboundState) -> Self {
        value.0
    }
}

impl trogon_decider::StateSnapshot for SlackInboundState {
    type Payload = Self;
}

impl AsRef<Self> for SlackInboundState {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotPayloadEncode for SlackInboundState {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        SnapshotPayloadEncode::encode(&self.0)
    }
}

impl SnapshotPayloadDecode for SlackInboundState {
    type Error = SlackInboundStateSnapshotPayloadError;

    fn decode(data: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        <state_v1::SlackInboundStateSnapshot as SnapshotPayloadDecode>::decode(data).map(Self)
    }
}

impl SnapshotType for SlackInboundState {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        state_v1::SlackInboundStateSnapshot::snapshot_type()
    }
}

impl Evolve<SlackInboundEvent> for SlackInboundState {
    type Error = SlackInboundError;

    fn evolve(mut self, event: &SlackInboundEvent) -> Result<Self, Self::Error> {
        match &event.event {
            Some(SlackInboundEventCase::ReplyReceived(item)) => {
                let (key, origin) = validate_received(item)?;
                if self.has_id(&item.id) || self.is_recorded(key, origin) {
                    return Err(SlackInboundError::Invalid("duplicate reply"));
                }
                self.0.pending.push(item.as_ref().clone());
                Ok(self)
            }
            Some(SlackInboundEventCase::ReplySettled(settled)) => {
                let index = self
                    .0
                    .pending
                    .iter()
                    .position(|item| item.id == settled.id)
                    .ok_or(SlackInboundError::Invalid("settled reply is not queued"))?;
                let item = self.0.pending.remove(index);
                let (key, origin) = reply_origin(&item).ok_or(SlackInboundError::Invalid("reply origin"))?;
                let entry = state_v1::SettledReply {
                    id: settled.id.clone(),
                    key: key.to_owned(),
                    origin: origin.clone().into(),
                    outcome: settled.outcome,
                };
                self.0.settled.push(entry);
                Ok(self)
            }
            None => Err(SlackInboundError::Invalid("event")),
        }
    }
}

/// Records one Slack reply in its thread's queue, once per Slack origin.
#[derive(Clone, Debug)]
pub struct ReceiveSlackReply {
    pub stream_id: String,
    pub received: ReplyReceived,
    /// Rejects the reply when the thread's queue is full. Only replies that
    /// were already accepted elsewhere, such as the retired KV queue, skip it.
    pub enforce_capacity: bool,
}

impl Decider for ReceiveSlackReply {
    type StreamId = str;
    type State = SlackInboundState;
    type Event = SlackInboundEvent;
    type DecideError = SlackInboundError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.stream_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let item = &command.received;
        let (key, origin) = validate_received(item)?;
        if state.is_recorded(key, origin) {
            return Err(SlackInboundError::AlreadyRecorded);
        }
        if state.has_id(&item.id) {
            return Err(SlackInboundError::DuplicateId);
        }
        if command.enforce_capacity
            && (state.pending().len() >= MAX_PENDING_PER_THREAD
                || state.pending_bytes() + item.encode_to_vec().len() > MAX_THREAD_QUEUE_BYTES)
        {
            return Err(SlackInboundError::Full);
        }
        Ok(Decision::event(SlackInboundEvent {
            event: Some(SlackInboundEventCase::ReplyReceived(Box::new(item.clone()))),
        }))
    }
}

/// Removes one queued reply after it was imported or discarded.
#[derive(Clone, Debug)]
pub struct SettleSlackReply {
    pub stream_id: String,
    pub id: String,
    pub outcome: SettleOutcome,
    pub reason: String,
}

impl Decider for SettleSlackReply {
    type StreamId = str;
    type State = SlackInboundState;
    type Event = SlackInboundEvent;
    type DecideError = SlackInboundError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.stream_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if command.outcome == SettleOutcome::SETTLE_OUTCOME_UNSPECIFIED {
            return Err(SlackInboundError::Invalid("settle outcome"));
        }
        if state.settled(&command.id).is_some() {
            return Err(SlackInboundError::AlreadySettled);
        }
        if !state.pending().iter().any(|item| item.id == command.id) {
            return Err(SlackInboundError::Unknown);
        }
        Ok(Decision::event(SlackInboundEvent {
            event: Some(SlackInboundEventCase::ReplySettled(Box::new(ReplySettled {
                id: command.id.clone(),
                outcome: command.outcome.into(),
                reason: command.reason.clone(),
            }))),
        }))
    }
}

#[cfg(test)]
mod tests;
