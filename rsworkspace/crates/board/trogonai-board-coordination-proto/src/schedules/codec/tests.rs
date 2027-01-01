use buffa::{EnumValue, MessageField};
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, SnapshotPayloadData, SnapshotPayloadDecode,
    SnapshotPayloadEncode, SnapshotType,
};

use super::*;
use trogonai_board_proto::v1 as board_v1;

fn decode(event_type: &str, payload: &[u8]) -> v1::ScheduleEvent {
    <v1::ScheduleEvent as EventDecode>::decode(EventData::new(event_type, payload))
        .unwrap()
        .into_decoded()
        .unwrap()
}

fn assert_case(case: ScheduleEventCase, public_kind: &str) {
    let event = v1::ScheduleEvent {
        event: Some(case.clone()),
    };

    assert_eq!(event.kind(), public_kind);
    assert_eq!(event.event_type().unwrap(), event_type_of(&case));

    let encoded = EventEncode::encode(&event).unwrap();
    let decoded = decode(event.event_type().unwrap(), &encoded);

    assert_eq!(decoded.event, Some(case));
}

fn event_type_of(case: &ScheduleEventCase) -> &'static str {
    match case {
        ScheduleEventCase::Created(_) => <v1::Created as buffa::MessageName>::FULL_NAME,
        ScheduleEventCase::Started(_) => <v1::Started as buffa::MessageName>::FULL_NAME,
        ScheduleEventCase::Delivered(_) => <v1::Delivered as buffa::MessageName>::FULL_NAME,
        ScheduleEventCase::Canceled(_) => <v1::Canceled as buffa::MessageName>::FULL_NAME,
        ScheduleEventCase::VercelCanceled(_) => <v1::VercelCanceled as buffa::MessageName>::FULL_NAME,
        ScheduleEventCase::AccessRevoked(_) => <v1::AccessRevoked as buffa::MessageName>::FULL_NAME,
    }
}

#[test]
fn every_schedule_event_case_round_trips_with_its_public_kind() {
    assert_case(v1::Created::default().into(), "schedule.created");
    assert_case(v1::Started::default().into(), "schedule.started");
    assert_case(v1::Delivered::default().into(), "schedule.delivered");
    assert_case(v1::Canceled::default().into(), "schedule.canceled");
    assert_case(v1::VercelCanceled::default().into(), "schedule.canceled");
    assert_case(v1::AccessRevoked::default().into(), "schedule.access_revoked");
}

#[test]
fn event_codec_rejects_missing_case() {
    let event = v1::ScheduleEvent::default();

    assert!(matches!(
        EventEncode::encode(&event),
        Err(ScheduleEventPayloadError::MissingEvent)
    ));
    assert!(matches!(
        event.event_type(),
        Err(ScheduleEventPayloadError::MissingEvent)
    ));
}

#[test]
fn event_decode_skips_unknown_type() {
    assert!(matches!(
        <v1::ScheduleEvent as EventDecode>::decode(EventData::new("trogonai.board.schedules.v1.Unknown", &[])),
        Ok(EventDecodeOutcome::Skipped)
    ));
}

#[test]
fn event_decode_rejects_malformed_payload() {
    assert!(matches!(
        <v1::ScheduleEvent as EventDecode>::decode(EventData::new(
            <v1::Created as buffa::MessageName>::FULL_NAME,
            b"\0"
        )),
        Err(ScheduleEventPayloadError::Decode(_))
    ));
}

fn channel(path: &str) -> board_v1::ChannelPath {
    board_v1::ChannelPath { value: path.to_owned() }
}

fn principal() -> board_v1::Principal {
    board_v1::Principal {
        kind: Some(board_v1::__buffa::oneof::principal::Kind::Person(Box::new(
            board_v1::PrincipalId {
                value: "user-1".to_owned(),
            },
        ))),
    }
}

fn full_state() -> state_v1::ScheduleStateSnapshot {
    let view = v1::ScheduleView {
        id: "sch_1".to_owned(),
        channel: MessageField::some(channel("ops")),
        owner: MessageField::some(board_v1::Owner {
            principal: MessageField::some(principal()),
            github: MessageField::some(board_v1::GithubIdentity {
                repository: "trogonai".to_owned(),
                repository_id: "repo-1".to_owned(),
                workflow_ref: Some("ci.yml".to_owned()),
                git_ref: Some("refs/heads/main".to_owned()),
                event: Some("push".to_owned()),
            }),
            profile: Some("maintainer".to_owned()),
            delegated_cap: MessageField::some(board_v1::Permissions {
                permissions: vec![board_v1::Permission::Read.into()],
            }),
            delegated_until: Some(42),
        }),
        spec: MessageField::some(v1::ScheduleSpec {
            first_at_ms: 100,
            every_ms: Some(10),
            times: Some(3),
            until_ms: Some(120),
            target: MessageField::some(v1::ScheduleTarget {
                target: Some(v1::__buffa::oneof::schedule_target::Target::Post(Box::new(
                    v1::schedule_target::Post {
                        channel: MessageField::some(channel("ops")),
                    },
                ))),
            }),
            content: MessageField::some(v1::ScheduleContent {
                markdown: "ship it".to_owned(),
                blocks: vec![v1::ScheduleBlock {
                    schema: "example".to_owned(),
                    data: "{\"n\":1}".to_owned(),
                }],
                attachments: vec![v1::ScheduleAttachment {
                    id: "att-1".to_owned(),
                    name: "log.txt".to_owned(),
                    content_type: "text/plain".to_owned(),
                    size: 12,
                }],
            }),
            labels: vec![v1::ScheduleLabel {
                key: "kind".to_owned(),
                value: "ops".to_owned(),
            }],
        }),
        delivered: 1,
        last_message: Some("msg_1".to_owned()),
        vercel: MessageField::some(v1::VercelSchedule {
            no_sync: true,
            author_profile: MessageField::some(v1::ActorProfile {
                name: "Ada".to_owned(),
                avatar: Some("https://example.invalid/ada.png".to_owned()),
                workflow_repository: Some("trogonai".to_owned()),
                workflow_repository_id: Some("repo-1".to_owned()),
            }),
            scope: MessageField::some(v1::GrantScope {
                entries: vec![v1::GrantScopeEntry {
                    pattern: MessageField::some(board_v1::ChannelPattern {
                        kind: Some(board_v1::__buffa::oneof::channel_pattern::Kind::Everywhere(
                            Box::default(),
                        )),
                    }),
                    permissions: MessageField::some(board_v1::Permissions {
                        permissions: vec![board_v1::Permission::Read.into(), board_v1::Permission::Post.into()],
                    }),
                }],
            }),
        }),
        cancellation: MessageField::some(v1::ScheduleCancellation {
            actor: "ada".to_owned(),
            principal: MessageField::some(principal()),
            workflow_repository_id: Some("repo-1".to_owned()),
            reason: EnumValue::from(v1::ScheduleCancellationReason::SCHEDULE_CANCELLATION_REASON_THREAD_DELETED),
        }),
        status: MessageField::some(v1::ScheduleStatus {
            state: Some(v1::__buffa::oneof::schedule_status::State::Delivering(Box::new(
                v1::schedule_status::Delivering { due_at_ms: 110 },
            ))),
        }),
    };

    state_v1::ScheduleStateSnapshot {
        view: MessageField::some(view),
    }
}

#[test]
fn state_snapshot_round_trips_with_its_generated_type_name() {
    let state = full_state();

    assert_eq!(
        <state_v1::ScheduleStateSnapshot as SnapshotType>::snapshot_type()
            .unwrap()
            .as_str(),
        <state_v1::ScheduleStateSnapshot as buffa::MessageName>::FULL_NAME
    );

    let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded =
        <state_v1::ScheduleStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)).unwrap();

    assert_eq!(decoded, state);
}

#[test]
fn state_snapshot_decode_rejects_malformed_payload() {
    assert!(
        <state_v1::ScheduleStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(b"\0")).is_err()
    );
}
