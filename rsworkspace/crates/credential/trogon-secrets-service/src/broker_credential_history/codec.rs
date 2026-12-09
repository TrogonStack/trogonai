use buffa::{Message as _, MessageName as _};
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
};
use trogonai_proto::secrets::credentials::v1alpha1::{
    CredentialBundleStaged, CredentialCleanupDebtRecorded, CredentialEstablished, CredentialEvent,
    CredentialInvalidated, CredentialMaterialDestroyed, CredentialMaterialRotated, CredentialProviderRevokeSettled,
    CredentialRefreshCommitted, CredentialRefreshDispatched, CredentialRefreshOutcomeUnknown,
    CredentialRefreshRejected, CredentialResealed, CredentialRevoked, CredentialStageDiscarded,
    CredentialStagePromoted, CredentialStagePromotionProtected, CredentialTokenSetPromoted, credential_event,
};

/// One `secrets/credentials` event envelope.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CredentialHistoryEvent(pub CredentialEvent);

impl CredentialHistoryEvent {
    /// Wraps one concrete credential event.
    pub fn from_event(event: credential_event::Event) -> Self {
        Self(CredentialEvent { event: Some(event) })
    }

    /// Borrows the protobuf envelope.
    pub fn as_proto(&self) -> &CredentialEvent {
        &self.0
    }
}

impl From<CredentialEvent> for CredentialHistoryEvent {
    fn from(value: CredentialEvent) -> Self {
        Self(value)
    }
}

macro_rules! event_conversion {
    ($type:ty, $variant:ident) => {
        impl From<$type> for CredentialHistoryEvent {
            fn from(event: $type) -> Self {
                Self::from_event(credential_event::Event::$variant(Box::new(event)))
            }
        }
    };
}

event_conversion!(CredentialEstablished, Established);
event_conversion!(CredentialMaterialRotated, MaterialRotated);
event_conversion!(CredentialBundleStaged, BundleStaged);
event_conversion!(CredentialStagePromoted, StagePromoted);
event_conversion!(CredentialStageDiscarded, StageDiscarded);
event_conversion!(CredentialTokenSetPromoted, TokenSetPromoted);
event_conversion!(CredentialRefreshDispatched, RefreshDispatched);
event_conversion!(CredentialRefreshCommitted, RefreshCommitted);
event_conversion!(CredentialRefreshRejected, RefreshRejected);
event_conversion!(CredentialRefreshOutcomeUnknown, RefreshOutcomeUnknown);
event_conversion!(CredentialInvalidated, Invalidated);
event_conversion!(CredentialResealed, Resealed);
event_conversion!(CredentialRevoked, Revoked);
event_conversion!(CredentialProviderRevokeSettled, ProviderRevokeSettled);
event_conversion!(CredentialMaterialDestroyed, MaterialDestroyed);
event_conversion!(CredentialCleanupDebtRecorded, CleanupDebtRecorded);
event_conversion!(CredentialStagePromotionProtected, StagePromotionProtected);

/// Payload-level failure for credential history codecs.
pub type CredentialHistoryPayloadError = EventPayloadError<buffa::DecodeError>;

impl EventType for CredentialHistoryEvent {
    type Error = CredentialHistoryPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        match self
            .0
            .event
            .as_ref()
            .ok_or(CredentialHistoryPayloadError::MissingEvent)?
        {
            credential_event::Event::Established(_) => Ok(CredentialEstablished::FULL_NAME),
            credential_event::Event::MaterialRotated(_) => Ok(CredentialMaterialRotated::FULL_NAME),
            credential_event::Event::BundleStaged(_) => Ok(CredentialBundleStaged::FULL_NAME),
            credential_event::Event::StagePromoted(_) => Ok(CredentialStagePromoted::FULL_NAME),
            credential_event::Event::StageDiscarded(_) => Ok(CredentialStageDiscarded::FULL_NAME),
            credential_event::Event::TokenSetPromoted(_) => Ok(CredentialTokenSetPromoted::FULL_NAME),
            credential_event::Event::RefreshDispatched(_) => Ok(CredentialRefreshDispatched::FULL_NAME),
            credential_event::Event::RefreshCommitted(_) => Ok(CredentialRefreshCommitted::FULL_NAME),
            credential_event::Event::RefreshRejected(_) => Ok(CredentialRefreshRejected::FULL_NAME),
            credential_event::Event::RefreshOutcomeUnknown(_) => Ok(CredentialRefreshOutcomeUnknown::FULL_NAME),
            credential_event::Event::Invalidated(_) => Ok(CredentialInvalidated::FULL_NAME),
            credential_event::Event::Resealed(_) => Ok(CredentialResealed::FULL_NAME),
            credential_event::Event::Revoked(_) => Ok(CredentialRevoked::FULL_NAME),
            credential_event::Event::ProviderRevokeSettled(_) => Ok(CredentialProviderRevokeSettled::FULL_NAME),
            credential_event::Event::MaterialDestroyed(_) => Ok(CredentialMaterialDestroyed::FULL_NAME),
            credential_event::Event::CleanupDebtRecorded(_) => Ok(CredentialCleanupDebtRecorded::FULL_NAME),
            credential_event::Event::StagePromotionProtected(_) => Ok(CredentialStagePromotionProtected::FULL_NAME),
        }
    }
}

impl EventEncode for CredentialHistoryEvent {
    type Error = CredentialHistoryPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self
            .0
            .event
            .as_ref()
            .ok_or(CredentialHistoryPayloadError::MissingEvent)?
        {
            credential_event::Event::Established(event) => Ok(event.encode_to_vec()),
            credential_event::Event::MaterialRotated(event) => Ok(event.encode_to_vec()),
            credential_event::Event::BundleStaged(event) => Ok(event.encode_to_vec()),
            credential_event::Event::StagePromoted(event) => Ok(event.encode_to_vec()),
            credential_event::Event::StageDiscarded(event) => Ok(event.encode_to_vec()),
            credential_event::Event::TokenSetPromoted(event) => Ok(event.encode_to_vec()),
            credential_event::Event::RefreshDispatched(event) => Ok(event.encode_to_vec()),
            credential_event::Event::RefreshCommitted(event) => Ok(event.encode_to_vec()),
            credential_event::Event::RefreshRejected(event) => Ok(event.encode_to_vec()),
            credential_event::Event::RefreshOutcomeUnknown(event) => Ok(event.encode_to_vec()),
            credential_event::Event::Invalidated(event) => Ok(event.encode_to_vec()),
            credential_event::Event::Resealed(event) => Ok(event.encode_to_vec()),
            credential_event::Event::Revoked(event) => Ok(event.encode_to_vec()),
            credential_event::Event::ProviderRevokeSettled(event) => Ok(event.encode_to_vec()),
            credential_event::Event::MaterialDestroyed(event) => Ok(event.encode_to_vec()),
            credential_event::Event::CleanupDebtRecorded(event) => Ok(event.encode_to_vec()),
            credential_event::Event::StagePromotionProtected(event) => Ok(event.encode_to_vec()),
        }
    }
}

impl EventDecode for CredentialHistoryEvent {
    type Error = CredentialHistoryPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let decoded = if event.event_type == CredentialEstablished::FULL_NAME {
            decode_as::<CredentialEstablished>(event.payload).map(credential_event::Event::from)
        } else if event.event_type == CredentialMaterialRotated::FULL_NAME {
            decode_as::<CredentialMaterialRotated>(event.payload).map(credential_event::Event::from)
        } else if event.event_type == CredentialBundleStaged::FULL_NAME {
            decode_as::<CredentialBundleStaged>(event.payload).map(credential_event::Event::from)
        } else if event.event_type == CredentialStagePromoted::FULL_NAME {
            decode_as::<CredentialStagePromoted>(event.payload).map(credential_event::Event::from)
        } else if event.event_type == CredentialStageDiscarded::FULL_NAME {
            decode_as::<CredentialStageDiscarded>(event.payload).map(credential_event::Event::from)
        } else if event.event_type == CredentialTokenSetPromoted::FULL_NAME {
            decode_as::<CredentialTokenSetPromoted>(event.payload).map(credential_event::Event::from)
        } else if event.event_type == CredentialRefreshDispatched::FULL_NAME {
            decode_as::<CredentialRefreshDispatched>(event.payload).map(credential_event::Event::from)
        } else if event.event_type == CredentialRefreshCommitted::FULL_NAME {
            decode_as::<CredentialRefreshCommitted>(event.payload).map(credential_event::Event::from)
        } else if event.event_type == CredentialRefreshRejected::FULL_NAME {
            decode_as::<CredentialRefreshRejected>(event.payload).map(credential_event::Event::from)
        } else if event.event_type == CredentialRefreshOutcomeUnknown::FULL_NAME {
            decode_as::<CredentialRefreshOutcomeUnknown>(event.payload).map(credential_event::Event::from)
        } else if event.event_type == CredentialInvalidated::FULL_NAME {
            decode_as::<CredentialInvalidated>(event.payload).map(credential_event::Event::from)
        } else if event.event_type == CredentialResealed::FULL_NAME {
            decode_as::<CredentialResealed>(event.payload).map(credential_event::Event::from)
        } else if event.event_type == CredentialRevoked::FULL_NAME {
            decode_as::<CredentialRevoked>(event.payload).map(credential_event::Event::from)
        } else if event.event_type == CredentialProviderRevokeSettled::FULL_NAME {
            decode_as::<CredentialProviderRevokeSettled>(event.payload).map(credential_event::Event::from)
        } else if event.event_type == CredentialMaterialDestroyed::FULL_NAME {
            decode_as::<CredentialMaterialDestroyed>(event.payload).map(credential_event::Event::from)
        } else if event.event_type == CredentialCleanupDebtRecorded::FULL_NAME {
            decode_as::<CredentialCleanupDebtRecorded>(event.payload).map(credential_event::Event::from)
        } else if event.event_type == CredentialStagePromotionProtected::FULL_NAME {
            decode_as::<CredentialStagePromotionProtected>(event.payload).map(credential_event::Event::from)
        } else {
            return Ok(EventDecodeOutcome::Skipped);
        };
        decoded
            .map(|event| EventDecodeOutcome::Decoded(Self::from_event(event)))
            .map_err(CredentialHistoryPayloadError::Decode)
    }
}

impl EventIdentity for CredentialHistoryEvent {}

fn decode_as<T: buffa::Message>(payload: &[u8]) -> Result<T, buffa::DecodeError> {
    T::decode_from_slice(payload)
}
