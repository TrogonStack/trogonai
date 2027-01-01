use std::convert::Infallible;

use serde::{Deserialize, Serialize};
use trogon_decider_runtime::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventType};
use trogonai_connection_audit_proto::audit::v1alpha1::{ModelInferenceUse, WorkloadUse};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Claimed {
    pub tenant: String,
    pub grant_project: String,
    pub grant: String,
    pub invocation: String,
    pub binding_id: String,
    pub owner_fence: u64,
    pub restore_epoch: u64,
    pub max_acknowledged_expiry: Option<i64>,
    #[serde(default)]
    pub workload: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AcceptanceRecorded {
    pub event_id: String,
    pub acknowledged_event_id: String,
    pub stream: String,
    pub sequence: u64,
    pub invocation_id: String,
    pub correlation_id: String,
    pub owner_fence: u64,
    pub restore_epoch: u64,
    #[serde(default)]
    pub workload_use: Option<WorkloadUse>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_use: Option<ModelInferenceUse>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SendIntent {
    pub owner_fence: u64,
    pub restore_epoch: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct OwnerFenced {
    pub owner_fence: u64,
    pub restore_epoch: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Terminal {
    Completed {
        event_id: String,
        owner_fence: u64,
        restore_epoch: u64,
        result: String,
        response_bytes: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_status: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_bytes_read: Option<u64>,
    },
    NotSent {
        event_id: String,
        owner_fence: u64,
        restore_epoch: u64,
        reason: String,
    },
    OutcomeUnknown {
        event_id: String,
        owner_fence: u64,
        restore_epoch: u64,
        reason: String,
    },
}

impl Terminal {
    pub fn event_id(&self) -> &str {
        match self {
            Self::Completed { event_id, .. }
            | Self::NotSent { event_id, .. }
            | Self::OutcomeUnknown { event_id, .. } => event_id,
        }
    }

    pub const fn owner_fence(&self) -> u64 {
        match self {
            Self::Completed { owner_fence, .. }
            | Self::NotSent { owner_fence, .. }
            | Self::OutcomeUnknown { owner_fence, .. } => *owner_fence,
        }
    }

    pub const fn restore_epoch(&self) -> u64 {
        match self {
            Self::Completed { restore_epoch, .. }
            | Self::NotSent { restore_epoch, .. }
            | Self::OutcomeUnknown { restore_epoch, .. } => *restore_epoch,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum RelayInvocationEvent {
    Claimed(Claimed),
    AcceptanceRecorded(Box<AcceptanceRecorded>),
    SendIntent(SendIntent),
    OwnerFenced(OwnerFenced),
    Terminal(Terminal),
}

impl EventIdentity for RelayInvocationEvent {}

impl EventType for RelayInvocationEvent {
    type Error = Infallible;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(match self {
            Self::Claimed(_) => CLAIMED,
            Self::AcceptanceRecorded(_) => ACCEPTANCE_RECORDED,
            Self::SendIntent(_) => SEND_INTENT,
            Self::OwnerFenced(_) => OWNER_FENCED,
            Self::Terminal(_) => TERMINAL,
        })
    }
}

impl EventEncode for RelayInvocationEvent {
    type Error = serde_json::Error;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self)
    }
}

impl EventDecode for RelayInvocationEvent {
    type Error = serde_json::Error;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        if !matches!(
            event.event_type,
            CLAIMED | ACCEPTANCE_RECORDED | SEND_INTENT | OWNER_FENCED | TERMINAL
        ) {
            return Ok(EventDecodeOutcome::Skipped);
        }
        serde_json::from_slice(event.payload).map(EventDecodeOutcome::Decoded)
    }
}

mod constants;
pub(crate) use constants::ACCEPTANCE_RECORDED;
pub(crate) use constants::CLAIMED;
pub(crate) use constants::OWNER_FENCED;
pub(crate) use constants::SEND_INTENT;
pub use constants::TERMINAL;
