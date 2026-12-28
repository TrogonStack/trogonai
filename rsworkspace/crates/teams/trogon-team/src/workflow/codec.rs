use super::constants::{CANCELLED, OPENED, PANEL_ACTIVATED, PANEL_SATISFIED, REVIEW, STEP_ACTIVATED, STEP_RESULT};
use trogon_decider::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventPayloadError, EventType};
use trogon_decider_runtime::EventIdentity;

use super::WorkflowEvent;
use super::events::{
    JobCancelled, JobOpened, PanelActivated, PanelSatisfied, ReviewRecorded, StepActivated, StepResultAccepted,
};

pub type WorkflowEventPayloadError = EventPayloadError<serde_json::Error>;

impl EventType for WorkflowEvent {
    type Error = WorkflowEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(match self {
            Self::Opened(_) => OPENED,
            Self::StepActivated(_) => STEP_ACTIVATED,
            Self::PanelActivated(_) => PANEL_ACTIVATED,
            Self::StepResultAccepted(_) => STEP_RESULT,
            Self::ReviewRecorded(_) => REVIEW,
            Self::PanelSatisfied(_) => PANEL_SATISFIED,
            Self::Cancelled(_) => CANCELLED,
        })
    }
}

impl EventEncode for WorkflowEvent {
    type Error = WorkflowEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self {
            Self::Opened(event) => serde_json::to_vec(event),
            Self::StepActivated(event) => serde_json::to_vec(event),
            Self::PanelActivated(event) => serde_json::to_vec(event),
            Self::StepResultAccepted(event) => serde_json::to_vec(event),
            Self::ReviewRecorded(event) => serde_json::to_vec(event),
            Self::PanelSatisfied(event) => serde_json::to_vec(event),
            Self::Cancelled(event) => serde_json::to_vec(event),
        }
        .map_err(WorkflowEventPayloadError::Decode)
    }
}

impl EventDecode for WorkflowEvent {
    type Error = WorkflowEventPayloadError;

    fn decode(data: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let event = match data.event_type {
            OPENED => WorkflowEvent::Opened(decode::<JobOpened>(data.payload)?),
            STEP_ACTIVATED => WorkflowEvent::StepActivated(decode::<StepActivated>(data.payload)?),
            PANEL_ACTIVATED => WorkflowEvent::PanelActivated(decode::<PanelActivated>(data.payload)?),
            STEP_RESULT => WorkflowEvent::StepResultAccepted(decode::<StepResultAccepted>(data.payload)?),
            REVIEW => WorkflowEvent::ReviewRecorded(decode::<ReviewRecorded>(data.payload)?),
            PANEL_SATISFIED => WorkflowEvent::PanelSatisfied(decode::<PanelSatisfied>(data.payload)?),
            CANCELLED => WorkflowEvent::Cancelled(decode::<JobCancelled>(data.payload)?),
            other => return Err(WorkflowEventPayloadError::unknown_event_type(other)),
        };
        Ok(EventDecodeOutcome::Decoded(event))
    }
}

fn decode<T: serde::de::DeserializeOwned>(payload: &[u8]) -> Result<T, WorkflowEventPayloadError> {
    serde_json::from_slice(payload).map_err(WorkflowEventPayloadError::Decode)
}

impl EventIdentity for WorkflowEvent {}
