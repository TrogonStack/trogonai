use buffa::{Message as _, MessageField, MessageName as _};
use trogon_decider_codec::{EventData, EventDecode, EventEncode, EventIdentity, EventPayloadError, EventType};
use trogonai_model_access_proto::provider_connections::v1alpha1::{
    self as v1, ProviderConnectionEvent, provider_connection_event::Event,
};

#[test]
fn persistence_uses_the_concrete_case_name_and_payload() -> Result<(), EventPayloadError<buffa::DecodeError>> {
    let revoked = v1::ProviderConnectionRevoked {
        connection_id: MessageField::some(v1::ProviderConnectionId { value: "c1".into() }),
    };
    let expected = revoked.encode_to_vec();
    let event = ProviderConnectionEvent {
        event: Some(Event::from(revoked)),
    };

    assert_eq!(event.event_id(), None);
    assert_eq!(event.event_type()?, v1::ProviderConnectionRevoked::FULL_NAME);
    assert_eq!(EventEncode::encode(&event)?, expected);
    assert_eq!(
        <ProviderConnectionEvent as EventDecode>::decode(EventData::new(event.event_type()?, &expected))?,
        Some(event)
    );
    Ok(())
}

#[test]
fn each_provider_connection_case_round_trips() -> Result<(), EventPayloadError<buffa::DecodeError>> {
    for case in [
        Event::Registered(Box::default()),
        Event::Activated(Box::default()),
        Event::BindingReplaced(Box::default()),
        Event::BindingRevoked(Box::default()),
        Event::Revoked(Box::default()),
        Event::ProfileSet(Box::default()),
        Event::RoutingPolicySet(Box::default()),
    ] {
        let event = ProviderConnectionEvent { event: Some(case) };
        let bytes = EventEncode::encode(&event)?;
        let decoded = <ProviderConnectionEvent as EventDecode>::decode(EventData::new(event.event_type()?, &bytes))?;
        assert_eq!(decoded, Some(event));
    }
    Ok(())
}

#[test]
fn an_unset_case_an_unknown_type_and_truncated_bytes_are_distinct_failures() {
    let empty = ProviderConnectionEvent::default();
    assert!(matches!(empty.event_type(), Err(EventPayloadError::MissingEvent)));
    assert!(matches!(
        EventEncode::encode(&empty),
        Err(EventPayloadError::MissingEvent)
    ));
    assert!(matches!(
        <ProviderConnectionEvent as EventDecode>::decode(EventData::new("unknown", &[])),
        Err(EventPayloadError::UnknownEventType { .. })
    ));
    assert!(matches!(
        <ProviderConnectionEvent as EventDecode>::decode(EventData::new(
            v1::ProviderConnectionRegistered::FULL_NAME,
            &[0x0a, 0x02, 0x12],
        )),
        Err(EventPayloadError::Decode(_))
    ));
}
