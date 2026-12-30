use serde::{Deserialize, Serialize};
use trogon_decider::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType};
use trogon_decider_runtime::EventIdentity;

use super::super::ChannelError;
use super::super::constants::{RECOVERY_ARCHIVED, RECOVERY_CURSOR, RECOVERY_LEFT, RECOVERY_ROTATED};
use super::super::domain::ChannelScope;
use super::super::events::{ChannelArchived, ChannelRotated, MemberLeft, ReaderCursorAdvanced};

/// Durable recovery history for a frozen legacy channel. Separate from [`super::super::ChannelEvent`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "body")]
pub enum ChannelRecoveryEvent {
    Archived(ChannelArchived),
    Rotated(ChannelRotated),
    Left(MemberLeft),
    CursorAdvanced(ReaderCursorAdvanced),
}

impl ChannelRecoveryEvent {
    pub fn revision(&self) -> u64 {
        match self {
            Self::Archived(event) => event.revision,
            Self::Rotated(event) => event.revision,
            Self::Left(event) => event.revision,
            Self::CursorAdvanced(event) => event.revision,
        }
    }

    pub fn scope(&self) -> &ChannelScope {
        match self {
            Self::Archived(event) => &event.scope,
            Self::Rotated(event) => &event.scope,
            Self::Left(event) => &event.scope,
            Self::CursorAdvanced(event) => &event.scope,
        }
    }
}

impl EventEncode for ChannelRecoveryEvent {
    type Error = ChannelError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self).map_err(|_| ChannelError::CorruptPayload)
    }
}

impl EventType for ChannelRecoveryEvent {
    type Error = ChannelError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(match self {
            Self::Archived(_) => RECOVERY_ARCHIVED,
            Self::Rotated(_) => RECOVERY_ROTATED,
            Self::Left(_) => RECOVERY_LEFT,
            Self::CursorAdvanced(_) => RECOVERY_CURSOR,
        })
    }
}

impl EventDecode for ChannelRecoveryEvent {
    type Error = ChannelError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        match event.event_type {
            RECOVERY_ARCHIVED | RECOVERY_ROTATED | RECOVERY_LEFT | RECOVERY_CURSOR => {
                let decoded = serde_json::from_slice::<ChannelRecoveryEvent>(event.payload)
                    .map_err(|_| ChannelError::CorruptPayload)?;
                if decoded.event_type()? != event.event_type {
                    return Err(ChannelError::CorruptPayload);
                }
                Ok(EventDecodeOutcome::Decoded(decoded))
            }
            _ => Err(ChannelError::CorruptPayload),
        }
    }
}

impl EventIdentity for ChannelRecoveryEvent {}
