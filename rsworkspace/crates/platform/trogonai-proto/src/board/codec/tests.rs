use trogon_decider_runtime::snapshot::{EncodedSnapshot, decode_snapshot};
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, SnapshotPayloadData, SnapshotPayloadDecode,
    SnapshotPayloadEncode, SnapshotType, StreamPosition,
};

use super::*;

fn decode(event_type: &str, payload: &[u8]) -> v1::BoardEvent {
    <v1::BoardEvent as EventDecode>::decode(EventData::new(event_type, payload))
        .unwrap()
        .into_decoded()
        .unwrap()
}

fn assert_case(case: BoardEventCase, public_kind: &str) {
    let event = v1::BoardEvent {
        event: Some(case.clone()),
    };

    assert_eq!(event.kind(), public_kind);
    assert_eq!(event.event_type().unwrap(), event_type_of(&case));

    let encoded = EventEncode::encode(&event).unwrap();
    let decoded = decode(event.event_type().unwrap(), &encoded);

    assert_eq!(decoded.event, Some(case));
}

fn event_type_of(case: &BoardEventCase) -> &'static str {
    match case {
        BoardEventCase::Created(_) => <v1::Created as buffa::MessageName>::FULL_NAME,
        BoardEventCase::ChannelCreated(_) => <v1::ChannelCreated as buffa::MessageName>::FULL_NAME,
        BoardEventCase::Granted(_) => <v1::Granted as buffa::MessageName>::FULL_NAME,
        BoardEventCase::GrantBundleCreated(_) => <v1::GrantBundleCreated as buffa::MessageName>::FULL_NAME,
        BoardEventCase::GrantBundleUpdated(_) => <v1::GrantBundleUpdated as buffa::MessageName>::FULL_NAME,
        BoardEventCase::ConnectorSyncChanged(_) => <v1::ConnectorSyncChanged as buffa::MessageName>::FULL_NAME,
        BoardEventCase::ConnectorSourceChanged(_) => <v1::ConnectorSourceChanged as buffa::MessageName>::FULL_NAME,
        BoardEventCase::TransferPermitAcquired(_) => <v1::TransferPermitAcquired as buffa::MessageName>::FULL_NAME,
        BoardEventCase::TransferPermitReleased(_) => <v1::TransferPermitReleased as buffa::MessageName>::FULL_NAME,
        BoardEventCase::AuthorizationChangePending(_) => {
            <v1::AuthorizationChangePending as buffa::MessageName>::FULL_NAME
        }
        BoardEventCase::SourceTransferAdmissionRecorded(_) => {
            <v1::SourceTransferAdmissionRecorded as buffa::MessageName>::FULL_NAME
        }
        BoardEventCase::AuthorizationChangeCompleted(_) => {
            <v1::AuthorizationChangeCompleted as buffa::MessageName>::FULL_NAME
        }
        BoardEventCase::Revoked(_) => <v1::Revoked as buffa::MessageName>::FULL_NAME,
        BoardEventCase::WatcherRegistered(_) => <v1::WatcherRegistered as buffa::MessageName>::FULL_NAME,
        BoardEventCase::WatcherRevoked(_) => <v1::WatcherRevoked as buffa::MessageName>::FULL_NAME,
    }
}

#[test]
fn every_board_event_case_round_trips_with_its_public_kind() {
    assert_case(v1::Created::default().into(), "board.created");
    assert_case(v1::ChannelCreated::default().into(), "channel.created");
    assert_case(v1::Granted::default().into(), "grant.created");
    assert_case(v1::GrantBundleCreated::default().into(), "grant.created");
    assert_case(v1::GrantBundleUpdated::default().into(), "grant.updated");
    assert_case(v1::ConnectorSyncChanged::default().into(), "connector.sync_changed");
    assert_case(v1::ConnectorSourceChanged::default().into(), "connector.source_changed");
    assert_case(v1::Revoked::default().into(), "grant.revoked");
    assert_case(v1::WatcherRegistered::default().into(), "watcher.registered");
    assert_case(v1::WatcherRevoked::default().into(), "watcher.revoked");
}

#[test]
fn event_codec_rejects_missing_case() {
    let event = v1::BoardEvent::default();

    assert!(matches!(
        EventEncode::encode(&event),
        Err(BoardEventPayloadError::MissingEvent)
    ));
    assert!(matches!(event.event_type(), Err(BoardEventPayloadError::MissingEvent)));
}

#[test]
fn event_decode_skips_unknown_type() {
    assert!(matches!(
        <v1::BoardEvent as EventDecode>::decode(EventData::new("trogonai.board.board.v1.Unknown", &[])),
        Ok(EventDecodeOutcome::Skipped)
    ));
}

#[test]
fn event_decode_rejects_malformed_payload() {
    assert!(matches!(
        <v1::BoardEvent as EventDecode>::decode(EventData::new(<v1::Created as buffa::MessageName>::FULL_NAME, b"\0")),
        Err(BoardEventPayloadError::Decode(_))
    ));
}

fn channel(path: &str) -> v1::ChannelPath {
    v1::ChannelPath { value: path.to_owned() }
}

fn pattern_everywhere() -> v1::ChannelPattern {
    v1::ChannelPattern {
        kind: Some(v1::__buffa::oneof::channel_pattern::Kind::Everywhere(Box::default())),
    }
}

fn principal() -> v1::Principal {
    v1::Principal {
        kind: Some(v1::__buffa::oneof::principal::Kind::Person(Box::new(v1::PrincipalId {
            value: "user-1".to_owned(),
        }))),
    }
}

fn permissions() -> v1::Permissions {
    v1::Permissions {
        permissions: vec![
            v1::Permission::Read.into(),
            v1::Permission::Post.into(),
            v1::Permission::Manage.into(),
        ],
    }
}

fn grantee() -> v1::Grantee {
    v1::Grantee {
        kind: Some(v1::__buffa::oneof::grantee::Kind::Individual(Box::new(principal()))),
    }
}

fn full_state() -> state_v1::BoardStateSnapshot {
    let grant = v1::Grant {
        id: "grant-1".to_owned(),
        pattern: pattern_everywhere().into(),
        grantee: grantee().into(),
        permissions: permissions().into(),
    };
    let bundle = v1::GrantBundle {
        id: "bundle-1".to_owned(),
        grantees: vec![grantee()],
        can: vec![v1::GrantRule {
            pattern: pattern_everywhere().into(),
            can: v1::GrantCan {
                kind: Some(v1::__buffa::oneof::grant_can::Kind::Native(Box::new(permissions()))),
            }
            .into(),
        }],
        match_subject_first: true,
    };
    let watcher = v1::Watcher {
        id: "watcher-1".to_owned(),
        filter: v1::EventFilter {
            channel: pattern_everywhere().into(),
            thread: Some("thread-1".to_owned()),
            labels: vec![v1::event_filter::Label {
                key: "kind".to_owned(),
                value: Some("bug".to_owned()),
            }],
            mention: Some("ada".to_owned()),
            author: Some("grace".to_owned()),
            text: Some("ship".to_owned()),
            kinds: vec!["channel.created".to_owned()],
            task_states: vec!["open".to_owned()],
            include_bookkeeping: true,
        }
        .into(),
        target: v1::Target {
            target: Some(v1::__buffa::oneof::target::Target::Nats("events.board".to_owned())),
        }
        .into(),
        owner: v1::Owner {
            principal: principal().into(),
            github: v1::GithubIdentity {
                repository: "trogonai".to_owned(),
                repository_id: "repo-1".to_owned(),
                workflow_ref: Some("ci.yml".to_owned()),
                git_ref: Some("refs/heads/main".to_owned()),
                event: Some("push".to_owned()),
            }
            .into(),
            profile: Some("maintainer".to_owned()),
            delegated_cap: permissions().into(),
            delegated_until: Some(42),
        }
        .into(),
    };

    state_v1::BoardStateSnapshot {
        transfer_permits: Vec::new(),
        released_transfer_permits: Vec::new(),
        pending_changes: Vec::new(),
        last_change_id: 0,
        source_admissions: Vec::new(),
        name: Some("Board".to_owned()),
        channels: vec![channel("ops"), channel("support")],
        grants: vec![state_v1::GrantEntry {
            id: "grant-1".to_owned(),
            grant: grant.into(),
        }],
        grant_bundles: vec![state_v1::GrantBundleEntry {
            id: "bundle-1".to_owned(),
            grant: bundle.into(),
        }],
        watchers: vec![state_v1::WatcherEntry {
            id: "watcher-1".to_owned(),
            watcher: watcher.into(),
        }],
        connector_sync: vec![state_v1::ConnectorSyncEntry {
            channel: channel("ops").into(),
            bindings: vec![v1::ConnectorSyncBinding {
                key: "slack".to_owned(),
                workload_id: v1::PrincipalId {
                    value: "worker".to_owned(),
                }
                .into(),
            }],
        }],
        connector_sources: vec![state_v1::ConnectorSourceEntry {
            workload_id: v1::PrincipalId {
                value: "worker".to_owned(),
            }
            .into(),
            bindings: vec![v1::ConnectorSourceBinding {
                channel: channel("ops").into(),
                workload_id: v1::PrincipalId {
                    value: "worker".to_owned(),
                }
                .into(),
                external_channel: v1::ExternalChannel {
                    value: "slack:C123".to_owned(),
                }
                .into(),
            }],
        }],
    }
}

#[test]
fn state_snapshot_round_trips_all_board_values() {
    let state = full_state();

    let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded =
        <state_v1::BoardStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)).unwrap();

    assert_eq!(decoded, state);
}

#[test]
fn state_snapshot_type_uses_generated_full_name() {
    assert_eq!(
        <state_v1::BoardStateSnapshot as SnapshotType>::snapshot_type()
            .unwrap()
            .as_str(),
        <state_v1::BoardStateSnapshot as buffa::MessageName>::FULL_NAME
    );
}

#[test]
fn state_snapshot_decode_rejects_malformed_payload() {
    assert!(<state_v1::BoardStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(b"\0")).is_err());
}

#[test]
fn state_snapshot_rejects_type_mismatch() {
    let state = full_state();
    let encoded = EncodedSnapshot::new(
        "trogonai.board.board.state.v1.WrongSnapshot",
        StreamPosition::try_new(7).unwrap(),
        state.encode_to_vec(),
    );

    assert!(matches!(
        decode_snapshot::<state_v1::BoardStateSnapshot>(encoded),
        Err(trogon_decider_runtime::snapshot::SnapshotDecodeError::UnexpectedType { .. })
    ));
}
