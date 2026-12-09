use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, SnapshotPayloadData, SnapshotPayloadDecode,
    SnapshotPayloadEncode, SnapshotType,
};

use super::*;

fn integration() -> v1::ProviderIntegration {
    v1::ProviderIntegration {
        source: "slack".into(),
        integration_id: "support".into(),
    }
}

fn location() -> v1::ProviderLocation {
    v1::ProviderLocation {
        location: Some(v1::__buffa::oneof::provider_location::Location::SlackChannel(Box::new(
            v1::SlackChannelLocation {
                team_id: "T01".into(),
                channel_id: "C01".into(),
            },
        ))),
    }
}

fn bound() -> v1::GatewayBindingEvent {
    v1::GatewayBindingEvent {
        event: Some(GatewayBindingEventCase::LocationBound(Box::new(
            v1::GatewayLocationBound {
                integration: integration().into(),
                location: location().into(),
                board_id: "brd-01jd0000000000000000000001".into(),
            },
        ))),
    }
}

fn poison() -> v1::GatewayIngressEvent {
    v1::GatewayIngressEvent {
        event: Some(GatewayIngressEventCase::PoisonRecorded(Box::new(
            v1::GatewayPoisonRecorded {
                integration: integration().into(),
                delivery_id: "Ev01".into(),
                subject: "slack-support.event.message".into(),
                reason: "malformed payload".into(),
                payload_sha256: "abcd".into(),
            },
        ))),
    }
}

#[test]
fn binding_events_round_trip_with_public_kind_and_protobuf_type() {
    let event = bound();

    assert_eq!(event.kind(), "gateway.location_bound");
    assert_eq!(
        event.event_type().unwrap(),
        <v1::GatewayLocationBound as buffa::MessageName>::FULL_NAME
    );
    let encoded = EventEncode::encode(&event).unwrap();
    let decoded =
        <v1::GatewayBindingEvent as EventDecode>::decode(EventData::new(event.event_type().unwrap(), &encoded))
            .unwrap()
            .into_decoded()
            .unwrap();
    assert_eq!(decoded, event);
}

#[test]
fn poison_events_round_trip_with_public_kind_and_protobuf_type() {
    let event = poison();

    assert_eq!(event.kind(), "gateway.poison_recorded");
    assert_eq!(
        event.event_type().unwrap(),
        <v1::GatewayPoisonRecorded as buffa::MessageName>::FULL_NAME
    );
    let encoded = EventEncode::encode(&event).unwrap();
    let decoded =
        <v1::GatewayIngressEvent as EventDecode>::decode(EventData::new(event.event_type().unwrap(), &encoded))
            .unwrap()
            .into_decoded()
            .unwrap();
    assert_eq!(decoded, event);
}

#[test]
fn event_codecs_reject_missing_cases_and_skip_unknown_types() {
    assert!(matches!(
        EventEncode::encode(&v1::GatewayBindingEvent::default()),
        Err(GatewayBindingEventPayloadError::MissingEvent)
    ));
    assert!(matches!(
        EventEncode::encode(&v1::GatewayIngressEvent::default()),
        Err(GatewayIngressEventPayloadError::MissingEvent)
    ));
    assert!(matches!(
        <v1::GatewayBindingEvent as EventDecode>::decode(EventData::new("example.Unknown", &[])),
        Ok(EventDecodeOutcome::Skipped)
    ));
    assert!(matches!(
        <v1::GatewayIngressEvent as EventDecode>::decode(EventData::new("example.Unknown", &[])),
        Ok(EventDecodeOutcome::Skipped)
    ));
}

#[test]
fn state_snapshots_round_trip_and_use_generated_full_names() {
    let binding = state_v1::GatewayBindingStateSnapshot {
        integration: integration().into(),
        location: location().into(),
        board_id: "brd-01jd0000000000000000000001".into(),
    };
    let encoded = SnapshotPayloadEncode::encode(&binding).unwrap();
    let decoded =
        <state_v1::GatewayBindingStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded))
            .unwrap();
    assert_eq!(decoded, binding);
    assert_eq!(
        <state_v1::GatewayBindingStateSnapshot as SnapshotType>::snapshot_type()
            .unwrap()
            .as_str(),
        <state_v1::GatewayBindingStateSnapshot as buffa::MessageName>::FULL_NAME
    );

    let ingress = state_v1::GatewayIngressStateSnapshot {
        integration: integration().into(),
        poison_records: vec![state_v1::GatewayPoisonRecord {
            delivery_id: "Ev01".into(),
            subject: "slack-support.event.message".into(),
            reason: "malformed payload".into(),
            payload_sha256: "abcd".into(),
        }],
    };
    let encoded = SnapshotPayloadEncode::encode(&ingress).unwrap();
    let decoded =
        <state_v1::GatewayIngressStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded))
            .unwrap();
    assert_eq!(decoded, ingress);
    assert_eq!(
        <state_v1::GatewayIngressStateSnapshot as SnapshotType>::snapshot_type()
            .unwrap()
            .as_str(),
        <state_v1::GatewayIngressStateSnapshot as buffa::MessageName>::FULL_NAME
    );
}
