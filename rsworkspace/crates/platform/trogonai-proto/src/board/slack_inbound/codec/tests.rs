use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, SnapshotPayloadData, SnapshotPayloadDecode,
    SnapshotPayloadEncode, SnapshotType,
};

use super::*;
use crate::board::threads::v1 as threads_v1;
use crate::board::v1 as board_v1;

fn origin() -> threads_v1::SlackImportOrigin {
    threads_v1::SlackImportOrigin {
        channel: "support:C0123ABC".into(),
        thread: "support:C0123ABC:1730000000.000001".into(),
        message: "1730000000.000002".into(),
    }
}

fn received() -> v1::SlackInboundEvent {
    v1::SlackInboundEvent {
        event: Some(SlackInboundEventCase::ReplyReceived(Box::new(v1::ReplyReceived {
            id: "01JAAAAAAAAAAAAAAAAAAAAAAA".into(),
            reply: v1::SlackReply {
                thread: "thr-1".into(),
                key: "support".into(),
                origin: origin().into(),
                author: "support:user:U1".into(),
                display: threads_v1::ActorProfile {
                    name: "Ada".into(),
                    ..Default::default()
                }
                .into(),
                content: threads_v1::Content {
                    markdown: "hello".into(),
                    ..Default::default()
                }
                .into(),
            }
            .into(),
            owner: board_v1::Owner::default().into(),
            channel: board_v1::ChannelPath {
                value: "support".into(),
            }
            .into(),
        }))),
    }
}

fn settled() -> v1::SlackInboundEvent {
    v1::SlackInboundEvent {
        event: Some(SlackInboundEventCase::ReplySettled(Box::new(v1::ReplySettled {
            id: "01JAAAAAAAAAAAAAAAAAAAAAAA".into(),
            outcome: v1::SettleOutcome::SETTLE_OUTCOME_IMPORTED.into(),
            reason: String::new(),
        }))),
    }
}

fn round_trip(event: &v1::SlackInboundEvent) -> v1::SlackInboundEvent {
    let encoded = EventEncode::encode(event).unwrap();
    <v1::SlackInboundEvent as EventDecode>::decode(EventData::new(event.event_type().unwrap(), &encoded))
        .unwrap()
        .into_decoded()
        .unwrap()
}

#[test]
fn received_round_trips_with_public_kind_and_protobuf_type() {
    let event = received();

    assert_eq!(event.kind(), "slack_inbound.reply_received");
    assert_eq!(
        event.event_type().unwrap(),
        <v1::ReplyReceived as buffa::MessageName>::FULL_NAME
    );
    assert_eq!(round_trip(&event), event);
}

#[test]
fn settled_round_trips_with_public_kind_and_protobuf_type() {
    let event = settled();

    assert_eq!(event.kind(), "slack_inbound.reply_settled");
    assert_eq!(
        event.event_type().unwrap(),
        <v1::ReplySettled as buffa::MessageName>::FULL_NAME
    );
    assert_eq!(round_trip(&event), event);
}

#[test]
fn event_codec_rejects_missing_case() {
    let event = v1::SlackInboundEvent::default();

    assert!(matches!(
        EventEncode::encode(&event),
        Err(SlackInboundEventPayloadError::MissingEvent)
    ));
    assert!(matches!(
        event.event_type(),
        Err(SlackInboundEventPayloadError::MissingEvent)
    ));
}

#[test]
fn event_decode_skips_unknown_type() {
    assert!(matches!(
        <v1::SlackInboundEvent as EventDecode>::decode(EventData::new("trogonai.board.slack_inbound.v1.Unknown", &[])),
        Ok(EventDecodeOutcome::Skipped)
    ));
}

#[test]
fn event_decode_rejects_malformed_payload() {
    assert!(matches!(
        <v1::SlackInboundEvent as EventDecode>::decode(EventData::new(
            <v1::ReplySettled as buffa::MessageName>::FULL_NAME,
            b"\0"
        )),
        Err(SlackInboundEventPayloadError::Decode(_))
    ));
}

#[test]
fn state_snapshot_round_trips_and_uses_generated_full_name() {
    let Some(SlackInboundEventCase::ReplyReceived(pending)) = received().event else {
        unreachable!("fixture is a received event");
    };
    let state = state_v1::SlackInboundStateSnapshot {
        pending: vec![*pending],
        settled: vec![state_v1::SettledReply {
            id: "01JBBBBBBBBBBBBBBBBBBBBBBB".into(),
            key: "support".into(),
            origin: origin().into(),
            outcome: v1::SettleOutcome::SETTLE_OUTCOME_DISCARDED.into(),
        }],
    };

    let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded =
        <state_v1::SlackInboundStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded))
            .unwrap();

    assert_eq!(decoded, state);
    assert_eq!(
        <state_v1::SlackInboundStateSnapshot as SnapshotType>::snapshot_type()
            .unwrap()
            .as_str(),
        <state_v1::SlackInboundStateSnapshot as buffa::MessageName>::FULL_NAME
    );
}
