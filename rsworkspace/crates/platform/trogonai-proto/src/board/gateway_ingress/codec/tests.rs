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
                recorded_at_ms: 1_000,
                expires_at_ms: 2_000,
                stream_sequence: 7,
                headers: vec![v1::GatewayDeliveryHeader {
                    name: "Nats-Msg-Id".into(),
                    value: "Ev01".into(),
                }],
                payload: b"{}".to_vec(),
                payload_retained: true,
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
fn poison_resolution_events_round_trip_with_public_kinds() {
    let events = [
        (
            GatewayIngressEventCase::PoisonDismissed(Box::new(v1::GatewayPoisonDismissed {
                delivery_id: "Ev01".into(),
                dismissed_at_ms: 3_000,
                recorded_at_ms: 1_000,
            })),
            "gateway.poison_dismissed",
            <v1::GatewayPoisonDismissed as buffa::MessageName>::FULL_NAME,
        ),
        (
            GatewayIngressEventCase::PoisonReplayed(Box::new(v1::GatewayPoisonReplayed {
                delivery_id: "Ev01".into(),
                attempt: 1,
                replayed_at_ms: 3_000,
                recorded_at_ms: 1_000,
            })),
            "gateway.poison_replayed",
            <v1::GatewayPoisonReplayed as buffa::MessageName>::FULL_NAME,
        ),
        (
            GatewayIngressEventCase::PoisonReplayFailed(Box::new(v1::GatewayPoisonReplayFailed {
                delivery_id: "Ev01".into(),
                attempt: 1,
                reason: "still malformed".into(),
                recorded_at_ms: 1_000,
            })),
            "gateway.poison_replay_failed",
            <v1::GatewayPoisonReplayFailed as buffa::MessageName>::FULL_NAME,
        ),
        (
            GatewayIngressEventCase::PoisonExpired(Box::new(v1::GatewayPoisonExpired {
                delivery_id: "Ev01".into(),
            })),
            "gateway.poison_expired",
            <v1::GatewayPoisonExpired as buffa::MessageName>::FULL_NAME,
        ),
        (
            GatewayIngressEventCase::PoisonLocated(Box::new(v1::GatewayPoisonLocated {
                delivery_id: "Ev01".into(),
                recorded_at_ms: 1_000,
                event_sequence: 42,
            })),
            "gateway.poison_located",
            <v1::GatewayPoisonLocated as buffa::MessageName>::FULL_NAME,
        ),
    ];
    for (case, kind, full_name) in events {
        let event = v1::GatewayIngressEvent { event: Some(case) };
        assert_eq!(event.kind(), kind);
        assert_eq!(event.event_type().unwrap(), full_name);
        let encoded = EventEncode::encode(&event).unwrap();
        let decoded = <v1::GatewayIngressEvent as EventDecode>::decode(EventData::new(full_name, &encoded))
            .unwrap()
            .into_decoded()
            .unwrap();
        assert_eq!(decoded, event);
    }
}

#[test]
fn a_poison_record_without_replay_fields_decodes_with_empty_defaults() {
    let legacy = v1::GatewayPoisonRecorded {
        integration: integration().into(),
        delivery_id: "Ev01".into(),
        subject: "slack-support.event.message".into(),
        reason: "malformed payload".into(),
        payload_sha256: "abcd".into(),
        ..Default::default()
    };
    let encoded = buffa::Message::encode_to_vec(&legacy);
    let decoded = <v1::GatewayIngressEvent as EventDecode>::decode(EventData::new(
        <v1::GatewayPoisonRecorded as buffa::MessageName>::FULL_NAME,
        &encoded,
    ))
    .unwrap()
    .into_decoded()
    .unwrap();
    let Some(GatewayIngressEventCase::PoisonRecorded(record)) = decoded.event else {
        panic!("expected a poison record");
    };
    assert_eq!(record.expires_at_ms, 0);
    assert!(record.headers.is_empty());
    assert!(!record.payload_retained);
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
            resolution: state_v1::GatewayPoisonResolution::GATEWAY_POISON_RESOLUTION_REPLAYED.into(),
            replay_attempts: 2,
            ..Default::default()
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
