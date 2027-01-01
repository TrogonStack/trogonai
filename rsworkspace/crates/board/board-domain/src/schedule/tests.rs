use super::*;
use crate::{
    board::{ChannelPattern, GithubIdentity, Permission, Permissions, Principal},
    thread::{ActorProfile, Attachment, Block, Content, Labels},
};
use trogon_decider::{EventData, EventDecode, EventEncode, EventType};
use trogon_decider_runtime::{SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType};
use trogon_decider_testing::terminal_reason;
use trogonai_board_coordination_proto::schedules::{state_v1, v1};

fn created() -> ScheduleEvent {
    let channel: ChannelPath = "ops".parse().unwrap();
    let spec = ScheduleSpec {
        first_at_ms: 100,
        every_ms: NonZeroU64::new(10),
        times: None,
        until_ms: Some(110),
        target: ScheduleTarget::Post {
            channel: channel.clone(),
        },
        content: Default::default(),
        labels: Default::default(),
    };
    let owner = Owner {
        github: None,
        principal: Principal::Person("ada".to_owned().try_into().unwrap()),
        profile: None,
        delegated_cap: None,
        delegated_until: None,
    };
    ScheduleEvent::Created {
        id: "schedule".into(),
        channel,
        spec: Box::new(spec),
        owner,
        vercel: None,
    }
}

fn scheduled() -> ScheduleState {
    ScheduleState::default().evolve(&created()).unwrap()
}

#[test]
fn schedule_creation_requires_matching_identity_and_valid_timing() {
    assert_eq!(
        ScheduleCommand::new("other".into(), created()).unwrap_err(),
        ScheduleError::IdMismatch
    );
    let mut event = created();
    let ScheduleEvent::Created { spec, .. } = &mut event else {
        unreachable!()
    };
    spec.until_ms = Some(99);
    assert_eq!(
        ScheduleCommand::new("schedule".into(), event.clone()).unwrap_err(),
        ScheduleError::InvalidTiming
    );
    assert_eq!(
        ScheduleState::default().evolve(&event),
        Err(ScheduleError::InvalidTiming)
    );
}

#[test]
fn schedule_decisions_reject_stale_occurrences_and_in_flight_cancellation() {
    trogon_decider_testing::TestCase::<ScheduleCommand>::new()
        .given([created()])
        .when(ScheduleCommand::new("schedule".into(), ScheduleEvent::Started { due_at_ms: 110 }).unwrap())
        .then_error(ScheduleError::Inactive);
    trogon_decider_testing::TestCase::<ScheduleCommand>::new()
        .given([created(), ScheduleEvent::Started { due_at_ms: 100 }])
        .when(ScheduleCommand::new("schedule".into(), ScheduleEvent::Canceled).unwrap())
        .then_error(ScheduleError::InFlight);
}

#[test]
fn interval_includes_the_until_deadline_and_rejects_duplicate_completions() {
    let first = scheduled().evolve(&ScheduleEvent::Started { due_at_ms: 100 }).unwrap();
    assert_eq!(terminal_reason(&first), None);
    assert_eq!(
        first.clone().evolve(&ScheduleEvent::Canceled),
        Err(ScheduleError::InFlight)
    );
    let next = first
        .evolve(&ScheduleEvent::Delivered {
            due_at_ms: 100,
            message_id: None,
        })
        .unwrap();
    assert_eq!(
        next.clone().evolve(&ScheduleEvent::Delivered {
            due_at_ms: 100,
            message_id: None
        }),
        Err(ScheduleError::Inactive)
    );
    assert_eq!(terminal_reason(&next), None);
    let finished = next
        .evolve(&ScheduleEvent::Started { due_at_ms: 110 })
        .unwrap()
        .evolve(&ScheduleEvent::Delivered {
            due_at_ms: 110,
            message_id: None,
        })
        .unwrap();
    assert_eq!(terminal_reason(&finished), Some(BoardScheduleTerminalReason::Finished));
    let finished = finished.0.unwrap();
    assert_eq!(finished.status, ScheduleStatus::Finished);
    assert_eq!(finished.delivered, 2);
}
#[test]
fn canceled_or_revoked_schedules_never_start_an_occurrence() {
    for (terminal, reason) in [
        (ScheduleEvent::Canceled, BoardScheduleTerminalReason::Canceled),
        (ScheduleEvent::AccessRevoked, BoardScheduleTerminalReason::AccessRevoked),
    ] {
        let state = scheduled().evolve(&terminal).unwrap();
        assert_eq!(terminal_reason(&state), Some(reason));
        trogon_decider_testing::TestCase::<ScheduleCommand>::new()
            .given([created(), terminal])
            .when(ScheduleCommand::new("schedule".into(), ScheduleEvent::Started { due_at_ms: 100 }).unwrap())
            .then_terminal(reason);
        assert_eq!(
            state.evolve(&ScheduleEvent::Started { due_at_ms: 100 }),
            Err(ScheduleError::Inactive)
        );
    }
}

#[test]
fn event_codec_uses_generated_contracts_and_keeps_public_kinds() {
    let events = [
        (created(), "schedule.created"),
        (ScheduleEvent::Started { due_at_ms: 100 }, "schedule.started"),
        (
            ScheduleEvent::Delivered {
                due_at_ms: 100,
                message_id: Some("msg_1".into()),
            },
            "schedule.delivered",
        ),
        (ScheduleEvent::Canceled, "schedule.canceled"),
        (
            ScheduleEvent::VercelCanceled(ScheduleCancellation {
                actor: "ada".into(),
                principal: Some(Principal::Person("ada".to_owned().try_into().unwrap())),
                workflow_repository_id: Some("repo-1".into()),
                reason: ScheduleCancellationReason::ThreadDeleted,
            }),
            "schedule.canceled",
        ),
        (ScheduleEvent::AccessRevoked, "schedule.access_revoked"),
    ];

    for (event, public_kind) in events {
        assert_eq!(event.kind(), public_kind);
        let encoded = EventEncode::encode(&event).unwrap();
        let decoded = <ScheduleEvent as EventDecode>::decode(EventData::new(event.event_type().unwrap(), &encoded))
            .unwrap()
            .unwrap();
        assert_eq!(decoded, event);
        assert_ne!(event.event_type().unwrap(), public_kind);
    }
}

#[test]
fn event_codec_skips_unknown_types_and_rejects_bad_payloads() {
    assert!(matches!(
        <ScheduleEvent as EventDecode>::decode(EventData::new("schedule.created", &[])),
        Ok(None)
    ));

    let created_type = <v1::Created as buffa::MessageName>::FULL_NAME;
    assert!(<ScheduleEvent as EventDecode>::decode(EventData::new(created_type, b"\0")).is_err());
}

#[test]
fn state_snapshot_payload_uses_generated_state() {
    let state = scheduled();

    assert_eq!(
        <ScheduleState as SnapshotType>::snapshot_type().unwrap().as_str(),
        <state_v1::ScheduleStateSnapshot as buffa::MessageName>::FULL_NAME
    );

    let encoded = <ScheduleState as SnapshotPayloadEncode>::encode(&state).unwrap();
    let decoded = <ScheduleState as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)).unwrap();
    assert_eq!(decoded, state);

    let empty = <ScheduleState as SnapshotPayloadEncode>::encode(&ScheduleState::default()).unwrap();
    let decoded = <ScheduleState as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&empty)).unwrap();
    assert_eq!(decoded, ScheduleState::default());
}

#[test]
fn restore_rejects_occurrences_inconsistent_with_the_schedule() {
    let mut view = scheduled().into_view().unwrap();
    view.delivered = 1;
    let invalid = ScheduleState(Some(view.clone()));
    let encoded = <ScheduleState as SnapshotPayloadEncode>::encode(&invalid).unwrap();
    assert!(<ScheduleState as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)).is_err());
    assert!(serde_json::from_value::<ScheduleState>(serde_json::to_value(&invalid).unwrap()).is_err());

    view.status = ScheduleStatus::Finished;
    assert_eq!(
        ScheduleState::try_from(Some(view.clone())),
        Err(ScheduleError::InvalidTiming)
    );
    view.delivered = 2;
    let finished = ScheduleState::try_from(Some(view.clone())).unwrap();
    assert_eq!(terminal_reason(&finished), Some(BoardScheduleTerminalReason::Finished));
    view.delivered = 3;
    assert_eq!(ScheduleState::try_from(Some(view)), Err(ScheduleError::InvalidTiming));
}

#[test]
fn state_snapshot_preserves_recurrence_content_and_authorization_fields() {
    let channel: ChannelPath = "ops".parse().unwrap();
    let mut scope = GrantScope::new();
    scope.insert(
        ChannelPattern::Exact(channel.clone()),
        Permissions::from([Permission::Read, Permission::Post]),
    );
    let mut labels = Labels::new();
    labels.insert("kind".into(), "release".into());
    let content = Content {
        markdown: "ship it".into(),
        blocks: vec![Block {
            schema: "example".into(),
            data_json: serde_json::json!({"count": 1, "ok": true}).to_string(),
        }],
        attachments: vec![Attachment {
            id: "att-1".into(),
            name: "log.txt".into(),
            content_type: "text/plain".into(),
            size: 42,
            ..Default::default()
        }],
    };
    let state = ScheduleState(Some(ScheduleView {
        id: "sch_1".into(),
        channel,
        owner: Owner {
            github: Some(Box::new(GithubIdentity {
                repository: "trogonai".into(),
                repository_id: "repo-1".into(),
                workflow_ref: Some("ci.yml".into()),
                git_ref: Some("refs/heads/main".into()),
                event: Some("push".into()),
            })),
            principal: Principal::Workload("worker".to_owned().try_into().unwrap()),
            profile: Some("automation".into()),
            delegated_cap: Some(Permissions::from([Permission::Post])),
            delegated_until: Some(99),
        },
        spec: ScheduleSpec {
            first_at_ms: 100,
            every_ms: NonZeroU64::new(10),
            times: NonZeroU32::new(3),
            until_ms: Some(120),
            target: ScheduleTarget::Reply { thread: "thr_1".into() },
            content,
            labels,
        },
        delivered: 1,
        last_message: Some("msg_1".into()),
        vercel: Some(VercelSchedule {
            no_sync: true,
            author_profile: Some(ActorProfile {
                name: "Ada".into(),
                avatar: Some("https://example.invalid/ada.png".into()),
                workflow_repository: Some("trogonai".into()),
                workflow_repository_id: Some("repo-1".into()),
            }),
            scope: Some(scope),
        }),
        cancellation: Some(ScheduleCancellation {
            actor: "ada".into(),
            principal: Some(Principal::Person("ada".to_owned().try_into().unwrap())),
            workflow_repository_id: Some("repo-1".into()),
            reason: ScheduleCancellationReason::ThreadDeleted,
        }),
        status: ScheduleStatus::Delivering { due_at_ms: 110 },
    }));

    let encoded = <ScheduleState as SnapshotPayloadEncode>::encode(&state).unwrap();
    let decoded = <ScheduleState as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)).unwrap();

    assert_eq!(decoded, state);
}
