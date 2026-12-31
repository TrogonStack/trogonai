use buffa::Message;
use std::convert::Infallible;
use trogon_decider::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType};
use trogon_decider_runtime::EventIdentity;
use trogonai_board_issues_proto::v1::{TransferContentCancelled, TransferContentState};

use super::constants::{CONTENT_CANCELLED, CONTENT_EVENT};

#[derive(Clone)]
pub(super) enum LifecycleEvent {
    Changed(TransferContentState),
    Cancelled(TransferContentCancelled),
}

impl LifecycleEvent {
    pub(super) fn effective(self) -> Option<TransferContentState> {
        match self {
            Self::Changed(state) => Some(state),
            Self::Cancelled(event) => event.effective.into_option(),
        }
    }
}

impl EventIdentity for LifecycleEvent {}

impl EventType for LifecycleEvent {
    type Error = Infallible;
    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(match self {
            Self::Changed(_) => CONTENT_EVENT,
            Self::Cancelled(_) => CONTENT_CANCELLED,
        })
    }
}

impl EventEncode for LifecycleEvent {
    type Error = Infallible;
    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(match self {
            Self::Changed(state) => state.encode_to_vec(),
            Self::Cancelled(event) => event.encode_to_vec(),
        })
    }
}

impl EventDecode for LifecycleEvent {
    type Error = buffa::DecodeError;
    fn decode(data: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        Ok(EventDecodeOutcome::Decoded(match data.event_type {
            CONTENT_EVENT => Self::Changed(TransferContentState::decode_from_slice(data.payload)?),
            CONTENT_CANCELLED => Self::Cancelled(TransferContentCancelled::decode_from_slice(data.payload)?),
            _ => return Ok(EventDecodeOutcome::Skipped),
        }))
    }
}
