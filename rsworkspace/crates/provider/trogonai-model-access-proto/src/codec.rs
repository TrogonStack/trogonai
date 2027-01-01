use buffa::Message as _;
use trogon_decider_codec::protobuf::{decode_event_case, event_type};
use trogon_decider_codec::{EventData, EventDecode, EventEncode, EventIdentity, EventPayloadError, EventType};

use crate::provider_connections::v1alpha1::{self as v1, provider_connection_event::Event};

impl EventIdentity for v1::ProviderConnectionEvent {}

impl EventType for v1::ProviderConnectionEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(match self.event.as_ref().ok_or(EventPayloadError::MissingEvent)? {
            Event::Registered(_) => event_type::<v1::ProviderConnectionRegistered>(),
            Event::Activated(_) => event_type::<v1::ProviderConnectionActivated>(),
            Event::BindingReplaced(_) => event_type::<v1::CredentialBindingReplaced>(),
            Event::BindingRevoked(_) => event_type::<v1::CredentialBindingRevoked>(),
            Event::Revoked(_) => event_type::<v1::ProviderConnectionRevoked>(),
            Event::ProfileSet(_) => event_type::<v1::ProviderConnectionProfileSet>(),
            Event::RoutingPolicySet(_) => event_type::<v1::ProviderRoutingPolicySet>(),
        })
    }
}

impl EventEncode for v1::ProviderConnectionEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(match self.event.as_ref().ok_or(EventPayloadError::MissingEvent)? {
            Event::Registered(inner) => inner.encode_to_vec(),
            Event::Activated(inner) => inner.encode_to_vec(),
            Event::BindingReplaced(inner) => inner.encode_to_vec(),
            Event::BindingRevoked(inner) => inner.encode_to_vec(),
            Event::Revoked(inner) => inner.encode_to_vec(),
            Event::ProfileSet(inner) => inner.encode_to_vec(),
            Event::RoutingPolicySet(inner) => inner.encode_to_vec(),
        })
    }
}

impl EventDecode for v1::ProviderConnectionEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn decode(event: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        let case = decode_event_case::<v1::ProviderConnectionRegistered, Event>(&event)
            .or_else(|| decode_event_case::<v1::ProviderConnectionActivated, Event>(&event))
            .or_else(|| decode_event_case::<v1::CredentialBindingReplaced, Event>(&event))
            .or_else(|| decode_event_case::<v1::CredentialBindingRevoked, Event>(&event))
            .or_else(|| decode_event_case::<v1::ProviderConnectionRevoked, Event>(&event))
            .or_else(|| decode_event_case::<v1::ProviderConnectionProfileSet, Event>(&event))
            .or_else(|| decode_event_case::<v1::ProviderRoutingPolicySet, Event>(&event))
            .ok_or_else(|| EventPayloadError::unknown_event_type(event.event_type))?
            .map_err(EventPayloadError::Decode)?;
        Ok(Some(Self { event: Some(case) }))
    }
}
