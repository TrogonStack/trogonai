use serde::{Deserialize, Serialize};
use trogon_decider::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType};
use trogon_decider_runtime::EventIdentity;

use super::ChannelError;
use super::domain::{ChannelPrincipal, ChannelScope, IdempotencyKey, MessageId, SealedPayloadRef};

use super::constants::{ARCHIVED, CREATED, CURSOR, JOINED, LEFT, POSTED, ROTATED};
/// Ordered history for one multicast channel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "body")]
pub enum ChannelEvent {
    Created(ChannelCreated),
    Joined(MemberJoined),
    Left(MemberLeft),
    Archived(ChannelArchived),
    Rotated(ChannelRotated),
    Posted(MessagePosted),
    CursorAdvanced(ReaderCursorAdvanced),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelCreated {
    pub scope: ChannelScope,
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberJoined {
    pub scope: ChannelScope,
    pub revision: u64,
    pub principal: ChannelPrincipal,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberLeft {
    pub scope: ChannelScope,
    pub revision: u64,
    pub principal: ChannelPrincipal,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelArchived {
    pub scope: ChannelScope,
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelRotated {
    pub scope: ChannelScope,
    pub revision: u64,
    pub successor_channel_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessagePosted {
    pub scope: ChannelScope,
    pub revision: u64,
    pub message_id: MessageId,
    pub sender: ChannelPrincipal,
    pub payload: SealedPayloadRef,
    pub reply_to: Option<MessageId>,
    pub mentions: Vec<ChannelPrincipal>,
    pub dedup_key: IdempotencyKey,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReaderCursorAdvanced {
    pub scope: ChannelScope,
    pub revision: u64,
    pub principal: ChannelPrincipal,
    pub cursor: u64,
}

impl ChannelEvent {
    pub fn revision(&self) -> u64 {
        match self {
            Self::Created(event) => event.revision,
            Self::Joined(event) => event.revision,
            Self::Left(event) => event.revision,
            Self::Archived(event) => event.revision,
            Self::Rotated(event) => event.revision,
            Self::Posted(event) => event.revision,
            Self::CursorAdvanced(event) => event.revision,
        }
    }

    pub fn scope(&self) -> &ChannelScope {
        match self {
            Self::Created(event) => &event.scope,
            Self::Joined(event) => &event.scope,
            Self::Left(event) => &event.scope,
            Self::Archived(event) => &event.scope,
            Self::Rotated(event) => &event.scope,
            Self::Posted(event) => &event.scope,
            Self::CursorAdvanced(event) => &event.scope,
        }
    }

    pub fn as_posted(&self) -> Option<&MessagePosted> {
        match self {
            Self::Posted(posted) => Some(posted),
            _ => None,
        }
    }
}

impl EventEncode for ChannelEvent {
    type Error = ChannelError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self).map_err(|_| ChannelError::CorruptPayload)
    }
}

impl EventType for ChannelEvent {
    type Error = ChannelError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(match self {
            Self::Created(_) => CREATED,
            Self::Joined(_) => JOINED,
            Self::Left(_) => LEFT,
            Self::Archived(_) => ARCHIVED,
            Self::Rotated(_) => ROTATED,
            Self::Posted(_) => POSTED,
            Self::CursorAdvanced(_) => CURSOR,
        })
    }
}

impl EventDecode for ChannelEvent {
    type Error = ChannelError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        match event.event_type {
            CREATED | JOINED | LEFT | ARCHIVED | ROTATED | POSTED | CURSOR => {
                let decoded =
                    serde_json::from_slice::<ChannelEvent>(event.payload).map_err(|_| ChannelError::CorruptPayload)?;
                if decoded.event_type()? != event.event_type {
                    return Err(ChannelError::CorruptPayload);
                }
                Ok(EventDecodeOutcome::Decoded(decoded))
            }
            _ => Err(ChannelError::CorruptPayload),
        }
    }
}

impl EventIdentity for ChannelEvent {}
