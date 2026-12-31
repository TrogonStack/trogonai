//! Protobuf event codecs for the broker streams.
//!
//! Acquisition events use the fully qualified protobuf name of their payload.
//! Custody events persist the whole `CustodyOperationEvent` envelope, because
//! the envelope carries the operation reference that replay must verify.

use buffa::{Message as _, MessageName as _};
use trogon_decider::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventPayloadError, EventType};
use trogon_decider_runtime::EventIdentity;
use trogonai_credential_broker_proto::custody::v1alpha1::CustodyOperationEvent;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquisitionAccepted, AcquisitionDispatched, AcquisitionEvent as ProtoAcquisitionEvent, AcquisitionFailed,
    AcquisitionOutcomeUnknown, AcquisitionReplyOutcomeUnknown, AcquisitionReplyPublished, AcquisitionReplyReserved,
    AcquisitionReplyWithheld, AcquisitionSucceeded, ModelAcquisitionAccepted, acquisition_event,
};

/// Broker-owned acquisition event envelope.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AcquisitionEvent(pub ProtoAcquisitionEvent);

impl AcquisitionEvent {
    /// Wraps one concrete acquisition event.
    pub fn from_event(event: acquisition_event::Event) -> Self {
        Self(ProtoAcquisitionEvent { event: Some(event) })
    }

    /// Borrows the protobuf envelope.
    pub fn as_proto(&self) -> &ProtoAcquisitionEvent {
        &self.0
    }

    /// Consumes the wrapper and returns the protobuf envelope.
    pub fn into_proto(self) -> ProtoAcquisitionEvent {
        self.0
    }
}

impl From<ProtoAcquisitionEvent> for AcquisitionEvent {
    fn from(value: ProtoAcquisitionEvent) -> Self {
        Self(value)
    }
}

/// Broker-owned custody operation event envelope.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CustodyOperationEventEnvelope(pub CustodyOperationEvent);

impl CustodyOperationEventEnvelope {
    /// Wraps one concrete custody operation event.
    pub fn from_parts(
        operation: trogonai_credential_broker_proto::custody::v1alpha1::CustodyOperationRef,
        event: trogonai_credential_broker_proto::custody::v1alpha1::custody_operation_event::Event,
    ) -> Self {
        Self(CustodyOperationEvent {
            operation: buffa::MessageField::some(operation),
            event: Some(event),
        })
    }

    /// Borrows the protobuf envelope.
    pub fn as_proto(&self) -> &CustodyOperationEvent {
        &self.0
    }

    /// Consumes the wrapper and returns the protobuf envelope.
    pub fn into_proto(self) -> CustodyOperationEvent {
        self.0
    }
}

impl From<CustodyOperationEvent> for CustodyOperationEventEnvelope {
    fn from(value: CustodyOperationEvent) -> Self {
        Self(value)
    }
}

/// Payload-level failure for broker event codecs.
pub type BrokerEventPayloadError = EventPayloadError<buffa::DecodeError>;

impl EventEncode for AcquisitionEvent {
    type Error = BrokerEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self.0.event.as_ref().ok_or(BrokerEventPayloadError::MissingEvent)? {
            acquisition_event::Event::Accepted(event) => Ok(event.encode_to_vec()),
            acquisition_event::Event::ModelAccepted(event) => Ok(event.encode_to_vec()),
            acquisition_event::Event::Dispatched(event) => Ok(event.encode_to_vec()),
            acquisition_event::Event::OutcomeUnknown(event) => Ok(event.encode_to_vec()),
            acquisition_event::Event::Succeeded(event) => Ok(event.encode_to_vec()),
            acquisition_event::Event::Failed(event) => Ok(event.encode_to_vec()),
            acquisition_event::Event::ReplyReserved(event) => Ok(event.encode_to_vec()),
            acquisition_event::Event::ReplyPublished(event) => Ok(event.encode_to_vec()),
            acquisition_event::Event::ReplyWithheld(event) => Ok(event.encode_to_vec()),
            acquisition_event::Event::ReplyOutcomeUnknown(event) => Ok(event.encode_to_vec()),
        }
    }
}

impl EventType for AcquisitionEvent {
    type Error = BrokerEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        match self.0.event.as_ref().ok_or(BrokerEventPayloadError::MissingEvent)? {
            acquisition_event::Event::Accepted(_) => Ok(AcquisitionAccepted::FULL_NAME),
            acquisition_event::Event::ModelAccepted(_) => Ok(ModelAcquisitionAccepted::FULL_NAME),
            acquisition_event::Event::Dispatched(_) => Ok(AcquisitionDispatched::FULL_NAME),
            acquisition_event::Event::OutcomeUnknown(_) => Ok(AcquisitionOutcomeUnknown::FULL_NAME),
            acquisition_event::Event::Succeeded(_) => Ok(AcquisitionSucceeded::FULL_NAME),
            acquisition_event::Event::Failed(_) => Ok(AcquisitionFailed::FULL_NAME),
            acquisition_event::Event::ReplyReserved(_) => Ok(AcquisitionReplyReserved::FULL_NAME),
            acquisition_event::Event::ReplyPublished(_) => Ok(AcquisitionReplyPublished::FULL_NAME),
            acquisition_event::Event::ReplyWithheld(_) => Ok(AcquisitionReplyWithheld::FULL_NAME),
            acquisition_event::Event::ReplyOutcomeUnknown(_) => Ok(AcquisitionReplyOutcomeUnknown::FULL_NAME),
        }
    }
}

impl EventDecode for AcquisitionEvent {
    type Error = BrokerEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let decoded = if event.event_type == AcquisitionAccepted::FULL_NAME {
            decode_as::<AcquisitionAccepted>(event.payload).map(acquisition_event::Event::from)
        } else if event.event_type == ModelAcquisitionAccepted::FULL_NAME {
            decode_as::<ModelAcquisitionAccepted>(event.payload).map(acquisition_event::Event::from)
        } else if event.event_type == AcquisitionDispatched::FULL_NAME {
            decode_as::<AcquisitionDispatched>(event.payload).map(acquisition_event::Event::from)
        } else if event.event_type == AcquisitionOutcomeUnknown::FULL_NAME {
            decode_as::<AcquisitionOutcomeUnknown>(event.payload).map(acquisition_event::Event::from)
        } else if event.event_type == AcquisitionSucceeded::FULL_NAME {
            decode_as::<AcquisitionSucceeded>(event.payload).map(acquisition_event::Event::from)
        } else if event.event_type == AcquisitionFailed::FULL_NAME {
            decode_as::<AcquisitionFailed>(event.payload).map(acquisition_event::Event::from)
        } else if event.event_type == AcquisitionReplyReserved::FULL_NAME {
            decode_as::<AcquisitionReplyReserved>(event.payload).map(acquisition_event::Event::from)
        } else if event.event_type == AcquisitionReplyPublished::FULL_NAME {
            decode_as::<AcquisitionReplyPublished>(event.payload).map(acquisition_event::Event::from)
        } else if event.event_type == AcquisitionReplyWithheld::FULL_NAME {
            decode_as::<AcquisitionReplyWithheld>(event.payload).map(acquisition_event::Event::from)
        } else if event.event_type == AcquisitionReplyOutcomeUnknown::FULL_NAME {
            decode_as::<AcquisitionReplyOutcomeUnknown>(event.payload).map(acquisition_event::Event::from)
        } else {
            return Ok(EventDecodeOutcome::Skipped);
        };
        decoded
            .map(|event| EventDecodeOutcome::Decoded(AcquisitionEvent(ProtoAcquisitionEvent { event: Some(event) })))
            .map_err(BrokerEventPayloadError::Decode)
    }
}

impl EventIdentity for AcquisitionEvent {}

impl EventEncode for CustodyOperationEventEnvelope {
    type Error = BrokerEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        if self.0.event.is_none() {
            return Err(BrokerEventPayloadError::MissingEvent);
        }
        Ok(self.0.encode_to_vec())
    }
}

impl EventType for CustodyOperationEventEnvelope {
    type Error = BrokerEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        if self.0.event.is_none() {
            return Err(BrokerEventPayloadError::MissingEvent);
        }
        Ok(CustodyOperationEvent::FULL_NAME)
    }
}

impl EventDecode for CustodyOperationEventEnvelope {
    type Error = BrokerEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        if event.event_type != CustodyOperationEvent::FULL_NAME {
            return Ok(EventDecodeOutcome::Skipped);
        }
        let decoded =
            CustodyOperationEvent::decode_from_slice(event.payload).map_err(BrokerEventPayloadError::Decode)?;
        if decoded.event.is_none() {
            return Err(BrokerEventPayloadError::MissingEvent);
        }
        Ok(EventDecodeOutcome::Decoded(Self(decoded)))
    }
}

impl EventIdentity for CustodyOperationEventEnvelope {}

fn decode_as<T: buffa::Message + buffa::MessageName>(payload: &[u8]) -> Result<T, buffa::DecodeError> {
    T::decode_from_slice(payload)
}

#[cfg(test)]
mod tests;
