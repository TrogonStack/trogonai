#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use board_domain::{ConnectorKey, ExternalChannel};

#[test]
fn connector_source_values_enforce_exact_canonical_namespaces_and_utf16_limits() {
    let key = ConnectorKey::try_from("acme-slack".to_owned()).expect("a valid connector key");
    assert_eq!(key.as_str(), "acme-slack");
    assert!(ConnectorKey::try_from("x".repeat(64)).is_ok());
    for invalid in [
        "",
        "*",
        "with:namespace",
        "slack/channel",
        "with space",
        &"x".repeat(65),
    ] {
        assert!(ConnectorKey::try_from(invalid.to_owned()).is_err());
    }
    let channel = ExternalChannel::new(&key, "acme-slack:C123".into()).expect("an exact provider channel");
    assert_eq!(channel.as_str(), "acme-slack:C123");
    assert_eq!(channel.key(), "acme-slack");
    let encoded = serde_json::to_string(&channel).unwrap();
    assert_eq!(encoded, r#""acme-slack:C123""#);
    assert_eq!(serde_json::from_str::<ExternalChannel>(&encoded).unwrap(), channel);
    for invalid in ["other:C123", "acme-slack:", "acme-slack:C123\0"] {
        assert!(
            ExternalChannel::new(&key, invalid.into()).is_err(),
            "accepted {invalid:?}"
        );
        if !invalid.starts_with("other:") {
            assert!(serde_json::from_str::<ExternalChannel>(&serde_json::to_string(invalid).unwrap()).is_err());
        }
    }
    for literal in [
        "acme-slack:C123:1727.1234",
        "acme-slack:*",
        "acme-slack:C123/*",
        "acme-slack:C123/",
        "acme-slack: C123",
        "acme-slack:C123\n",
        "acme-slack:room: opaque */../literal",
    ] {
        let channel = ExternalChannel::new(&key, literal.into()).unwrap();
        assert_eq!(channel.as_str(), literal);
        assert_eq!(
            serde_json::from_str::<ExternalChannel>(&serde_json::to_string(&channel).unwrap()).unwrap(),
            channel
        );
    }
    let short = ConnectorKey::try_from("s".to_owned()).unwrap();
    assert!(ExternalChannel::new(&short, format!("s:{}", "x".repeat(298))).is_ok());
    assert!(ExternalChannel::new(&short, format!("s:{}", "x".repeat(299))).is_err());
    assert!(ExternalChannel::new(&short, format!("s:{}", "😀".repeat(149))).is_ok());
    assert!(ExternalChannel::new(&short, format!("s:{}", "😀".repeat(150))).is_err());
    let github = ConnectorKey::try_from("github".to_owned()).unwrap();
    assert!(ExternalChannel::new(&github, "github:acme/repo".into()).is_ok());
}

use board_domain::{
    ConnectorSourceBinding, ConnectorSourceChange,
    board::{Board, BoardAction, BoardError, BoardEvent, ConnectorSyncGrant},
};
use trogon_decider::{EventData, EventDecode, EventEncode, EventType};
use trogon_decider_runtime::{SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode};

fn apply(board: &mut Board, action: BoardAction) {
    let event = board.decide(&action).unwrap();
    let event = BoardEvent::decode(EventData::new(event.event_type().unwrap(), &event.encode().unwrap()))
        .unwrap()
        .expect("expected decoded source audit event");
    board.apply(&event).unwrap();
}

fn board() -> Board {
    let mut board = Board::default();
    apply(
        &mut board,
        BoardAction::Create {
            name: "Engineering".into(),
        },
    );
    for path in ["support/a", "support/b"] {
        apply(
            &mut board,
            BoardAction::CreateChannel {
                path: path.parse().unwrap(),
            },
        );
    }
    board
}

fn opt_in(board: &mut Board, channel: &str, workload: &str, key: &str, enabled: bool) {
    apply(
        board,
        BoardAction::SetConnectorSync(ConnectorSyncGrant {
            channel: channel.parse().unwrap(),
            workload_id: workload.to_owned().try_into().unwrap(),
            key: key.into(),
            enabled,
        }),
    );
}

fn binding(channel: &str, workload: &str, external: &str) -> ConnectorSourceBinding {
    ConnectorSourceBinding::new(
        channel.parse().unwrap(),
        workload.to_owned().try_into().unwrap(),
        external.to_owned().try_into().unwrap(),
    )
}

fn bind(board: &mut Board, binding: ConnectorSourceBinding) {
    apply(
        board,
        BoardAction::SetConnectorSource(ConnectorSourceChange::Bind(binding)),
    );
}

#[test]
fn connector_binding_uniqueness_requires_exact_opt_in_and_explicit_unbind() {
    let mut board = board();
    let source = binding("support/a", "worker", "slack:C123");
    assert!(matches!(
        board.decide(&BoardAction::SetConnectorSource(ConnectorSourceChange::Bind(
            source.clone()
        ))),
        Err(BoardError::ConnectorSourceOptInMissing)
    ));
    opt_in(&mut board, "support/a", "worker", "slack", true);
    bind(&mut board, source.clone());
    let workload = "worker".to_owned().try_into().unwrap();
    assert_eq!(
        board.connector_source_channel(&workload, "slack", "slack:C123"),
        Some(source.channel())
    );
    assert_eq!(board.connector_sources().collect::<Vec<_>>(), [&source]);
    bind(&mut board, source.clone());
    assert_eq!(board.connector_sources().count(), 1);
    opt_in(&mut board, "support/b", "worker", "slack", true);
    let conflicting = binding("support/b", "worker", "slack:C123");
    for change in [
        ConnectorSourceChange::Bind(conflicting.clone()),
        ConnectorSourceChange::Unbind(conflicting.clone()),
    ] {
        assert!(matches!(
            board.decide(&BoardAction::SetConnectorSource(change)),
            Err(BoardError::ConnectorSourceConflict)
        ));
    }
    assert_eq!(board.connector_sources().collect::<Vec<_>>(), [&source]);
    apply(
        &mut board,
        BoardAction::SetConnectorSource(ConnectorSourceChange::Unbind(source.clone())),
    );
    apply(
        &mut board,
        BoardAction::SetConnectorSource(ConnectorSourceChange::Unbind(source)),
    );
    assert!(
        board
            .connector_source_channel(&workload, "slack", "slack:C123")
            .is_none()
    );
    bind(&mut board, conflicting.clone());
    assert_eq!(
        board.connector_source_channel(&workload, "slack", "slack:C123"),
        Some(conflicting.channel())
    );
}

#[test]
fn disabling_opt_in_atomically_clears_only_matching_sources_and_replay_retains_the_rest() {
    let mut board = board();
    opt_in(&mut board, "support/a", "worker", "slack", true);
    opt_in(&mut board, "support/b", "worker", "slack", true);
    opt_in(&mut board, "support/a", "other", "other", true);
    let removed = binding("support/a", "worker", "slack:C123");
    let retained = binding("support/b", "worker", "slack:C456");
    let other = binding("support/a", "other", "other:C123");
    for source in [&removed, &retained, &other] {
        bind(&mut board, source.clone());
    }
    let encoded = board.snapshot_state().encode().unwrap();
    let restored = Board::try_from(
        <trogonai_proto::board::state_v1::BoardStateSnapshot as SnapshotPayloadDecode>::decode(
            SnapshotPayloadData::new(&encoded),
        )
        .unwrap(),
    )
    .unwrap();
    let mut restored = restored;
    assert_eq!(restored, board);
    opt_in(&mut restored, "support/a", "worker", "slack", false);
    assert_eq!(restored.connector_sources().count(), 2);
    let worker = "worker".to_owned().try_into().unwrap();
    assert!(
        restored
            .connector_source_channel(&worker, "slack", "slack:C123")
            .is_none()
    );
    assert!(
        restored
            .connector_source_channel(&worker, "wrong", "slack:C456")
            .is_none()
    );
    assert!(
        restored
            .connector_source_channel(&"other".to_owned().try_into().unwrap(), "slack", "slack:C456")
            .is_none()
    );
    assert_eq!(
        restored.connector_source_channel(&worker, "slack", "slack:C456"),
        Some(retained.channel())
    );
    assert_eq!(
        restored.connector_source_channel(&"other".to_owned().try_into().unwrap(), "other", "other:C123"),
        Some(other.channel())
    );
    opt_in(&mut restored, "support/a", "worker", "slack", true);
    assert!(
        restored
            .connector_source_channel(&worker, "slack", "slack:C123")
            .is_none()
    );
}

#[test]
fn generated_state_and_events_round_trip_without_legacy_json() {
    let mut board = board();
    opt_in(&mut board, "support/a", "worker", "slack", true);
    bind(&mut board, binding("support/a", "worker", "slack:C123"));

    let encoded = board.snapshot_state().encode().unwrap();
    let restored = Board::try_from(
        <trogonai_proto::board::state_v1::BoardStateSnapshot as SnapshotPayloadDecode>::decode(
            SnapshotPayloadData::new(&encoded),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(restored, board);

    let event = board
        .decide(&BoardAction::CreateChannel {
            path: "support/new".parse().unwrap(),
        })
        .unwrap();
    assert_eq!(event.kind(), "channel.created");
    let encoded = event.encode().unwrap();
    let decoded = BoardEvent::decode(EventData::new(event.event_type().unwrap(), &encoded)).unwrap();
    assert_eq!(decoded, Some(event));
    assert!(
        BoardEvent::decode(EventData::new(
            <trogonai_proto::board::v1::ConnectorSyncChanged as buffa::MessageName>::FULL_NAME,
            b"\0",
        ))
        .is_err()
    );
}

#[test]
fn bindings_refuse_missing_channels_and_mismatched_workload_or_key_opt_ins() {
    let mut board = board();
    let missing = binding("support/missing", "worker", "slack:C123");
    assert!(matches!(
        board.decide(&BoardAction::SetConnectorSource(ConnectorSourceChange::Bind(missing))),
        Err(BoardError::ConnectorSyncChannelMissing)
    ));
    opt_in(&mut board, "support/a", "worker", "slack", true);
    for invalid in [
        binding("support/a", "other", "slack:C123"),
        binding("support/a", "worker", "other:C123"),
    ] {
        assert!(matches!(
            board.decide(&BoardAction::SetConnectorSource(ConnectorSourceChange::Bind(invalid))),
            Err(BoardError::ConnectorSourceOptInMissing)
        ));
    }
    let source = binding("support/a", "worker", "slack:C123");
    bind(&mut board, source.clone());
    let foreign = binding("support/a", "other", "slack:C123");
    apply(
        &mut board,
        BoardAction::SetConnectorSource(ConnectorSourceChange::Unbind(foreign)),
    );
    assert_eq!(board.connector_sources().collect::<Vec<_>>(), [&source]);
}

#[test]
fn connector_source_snapshot_requires_matching_channel_key_and_workload_opt_in() {
    let mut board = board();
    opt_in(&mut board, "support/a", "worker", "slack", true);
    bind(&mut board, binding("support/a", "worker", "slack:C123"));
    let good = board.snapshot_state().clone();
    assert!(Board::try_from(good.clone()).is_ok());

    let mut missing = good.clone();
    missing.connector_sync.clear();
    let mut wrong_channel = good.clone();
    wrong_channel.connector_sync[0].channel.as_option_mut().unwrap().value = "support/b".into();
    let mut wrong_key = good.clone();
    wrong_key.connector_sync[0].bindings[0].key = "github".into();
    let mut wrong_workload = good;
    wrong_workload.connector_sync[0].bindings[0]
        .workload_id
        .as_option_mut()
        .unwrap()
        .value = "other".into();

    for snapshot in [missing, wrong_channel, wrong_key, wrong_workload] {
        assert!(Board::try_from(snapshot).is_err());
    }
}

#[test]
fn replay_rejects_connector_bindings_without_opt_in_before_mutating_the_board() {
    let mut source = board();
    opt_in(&mut source, "support/a", "worker", "slack", true);
    let bind = source
        .decide(&BoardAction::SetConnectorSource(ConnectorSourceChange::Bind(binding(
            "support/a",
            "worker",
            "slack:C123",
        ))))
        .unwrap();
    let mut target = board();
    let before = target.snapshot_state().clone();
    assert!(target.apply(&bind).is_err());
    assert_eq!(target.snapshot_state(), &before);
    assert_eq!(target.connector_sources().count(), 0);
}
