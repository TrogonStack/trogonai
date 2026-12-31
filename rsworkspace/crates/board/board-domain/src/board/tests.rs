use super::*;
use Permission::*;
use trogon_decider::{EventData, EventDecode, EventEncode, EventType};
use trogon_decider_runtime::{SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType};

fn person(id: &str) -> Principal {
    Principal::Person(id.to_string().try_into().unwrap())
}

fn caller(id: &str) -> AccessContext {
    AccessContext {
        github: None,
        principal: person(id),
        groups: BTreeSet::from(["engineering".to_owned()]),
        role_cap: [Read, Post, Label, Manage].into(),
        delegated_cap: None,
    }
}

fn apply(board: &mut Board, action: BoardAction) {
    let event = board.decide(&action).unwrap();
    let roundtrip = serde_json::from_slice(&serde_json::to_vec(&event).unwrap()).unwrap();
    board.apply(&roundtrip).unwrap();
}

fn board() -> Board {
    let mut board = Board::default();
    apply(
        &mut board,
        BoardAction::Create {
            name: "Engineering".into(),
        },
    );
    board
}

fn snapshot_bytes(board: &Board) -> Vec<u8> {
    <state_v1::BoardStateSnapshot as SnapshotPayloadEncode>::encode(board.snapshot_state()).unwrap()
}

fn grant(board: &mut Board, id: &str, pattern: &str, grantee: Grantee, permissions: &[Permission]) {
    apply(
        board,
        BoardAction::Grant(Grant {
            id: id.into(),
            pattern: pattern.to_string().try_into().unwrap(),
            grantee,
            permissions: permissions.iter().copied().collect(),
        }),
    );
}

#[test]
fn grant_entries_borrow_ids_from_native_and_bundled_grants() {
    let mut board = board();
    grant(&mut board, "native", "*", Grantee::Everyone, &[Read]);
    let bundle = GrantBundle {
        id: "bundle".into(),
        grantees: vec![Grantee::AllPeople, Grantee::AllWorkloads],
        can: BTreeMap::from([(ChannelPattern::Everywhere, GrantCan::All)]),
        match_subject_first: true,
    };
    board
        .apply(&board_event(v1::GrantBundleCreated {
            grant: grant_bundle_to_proto(&bundle).into(),
            ..Default::default()
        }))
        .unwrap();

    let native_id = board.grants().next().unwrap().id.as_ptr();
    let bundle_id = board.grant_bundles().next().unwrap().id.as_ptr();
    let mut entries = board.view.grant_entries();
    for expected in [native_id, bundle_id, bundle_id] {
        assert_eq!(entries.next().unwrap().id.as_ptr(), expected);
    }
    assert!(entries.next().is_none());
}

#[test]
fn a_private_pattern_without_a_caller_grant_never_falls_back_to_wildcard() {
    let mut board = board();
    grant(&mut board, "global", "*", Grantee::Everyone, &[Read, Post]);
    grant(
        &mut board,
        "alice",
        "security/",
        Grantee::Individual(person("alice")),
        &[Read],
    );
    let denied = board.resolve(&caller("bob"), &"security/incident".parse().unwrap());
    assert_eq!(
        denied.pattern,
        Some(ChannelPattern::Subtree("security".parse().unwrap()))
    );
    assert!(denied.grant_ids.is_empty());
    assert!(denied.permissions.is_empty());
}

#[test]
fn codec_accepts_only_matching_board_envelopes() {
    let event = BoardEvent {
        event: Some(v1::Created { name: "dev".into() }.into()),
    };
    let event_type = event.event_type().unwrap();
    let bytes = event.encode().unwrap();
    assert_eq!(
        BoardEvent::decode(EventData::new(event_type, &bytes)).unwrap(),
        Some(event)
    );
    assert!(BoardEvent::decode(EventData::new(<v1::Revoked as buffa::MessageName>::FULL_NAME, b"\0")).is_err());
    assert!(
        BoardEvent::decode(EventData::new("message.edited", b"unknown"))
            .unwrap()
            .is_none()
    );
}

#[test]
fn exact_beats_longest_matching_subtree_then_individual_beats_group() {
    let mut board = board();
    grant(&mut board, "wild", "*", Grantee::Everyone, &[Read, Post]);
    grant(&mut board, "security", "security/", Grantee::Everyone, &[]);
    grant(
        &mut board,
        "restricted",
        "security/private/",
        Grantee::Everyone,
        &[Read],
    );
    grant(
        &mut board,
        "alice",
        "security/",
        Grantee::Individual(person("alice")),
        &[Read, Post, Manage],
    );
    grant(&mut board, "exact", "security/private/a", Grantee::Everyone, &[Label]);
    let alice = caller("alice");
    let bob = caller("bob");
    let resolve = |who, path: &str| board.resolve(who, &path.parse().unwrap());
    assert_eq!(resolve(&bob, "security").grant_ids, ["security"]);
    assert!(resolve(&bob, "security/sub").permissions.is_empty());
    assert_eq!(resolve(&alice, "security/sub").grant_ids, ["alice"]);
    assert_eq!(resolve(&alice, "security/private/sub").grant_ids, ["restricted"]);
    assert_eq!(resolve(&alice, "security/private/a").grant_ids, ["exact"]);
    assert_eq!(resolve(&bob, "security-other").grant_ids, ["wild"]);
}

#[test]
fn tied_grants_union_before_role_and_delegated_caps_and_revocation() {
    let mut board = board();
    grant(
        &mut board,
        "group",
        "*",
        Grantee::Group("engineering".into()),
        &[Read, Manage],
    );
    grant(&mut board, "people", "*", Grantee::AllPeople, &[Post]);
    grant(&mut board, "workloads", "*", Grantee::AllWorkloads, &[Label]);
    let mut subject = caller("bob");
    let channel = "dev".parse().unwrap();
    subject.role_cap = [Read, Post].into();
    let decision = board.resolve(&subject, &channel);
    assert_eq!(decision.grant_ids, ["group", "people"]);
    assert_eq!(decision.permissions, [Read, Post].into());
    assert!(decision.allows_reply());
    let narrowed = subject.narrow(&[Read].into()).narrow(&[Post, Read, Manage].into());
    assert_eq!(board.resolve(&narrowed, &channel).permissions, [Read].into());
    apply(
        &mut board,
        BoardAction::Revoke {
            grant_id: "group".into(),
        },
    );
    let decision = board.resolve(&subject, &channel);
    assert_eq!(decision.grant_ids, ["people"]);
    assert!(!decision.allows_reply());
    subject.principal = Principal::Workload("bob".to_owned().try_into().unwrap());
    assert_eq!(board.resolve(&subject, &channel).grant_ids, ["workloads"]);
}

#[test]
fn channels_and_grants_require_a_board_and_reject_duplicate_writes() {
    let mut board = Board::default();
    let channel = BoardAction::CreateChannel {
        path: "dev/ci".parse().unwrap(),
    };
    assert_eq!(board.decide(&channel), Err(BoardError::BoardMissing));
    let create = BoardAction::Create { name: "CI".into() };
    apply(&mut board, create.clone());
    assert_eq!(board.decide(&create), Err(BoardError::BoardExists));
    apply(&mut board, channel.clone());
    assert_eq!(board.decide(&channel), Err(BoardError::ChannelExists));
    assert!(board.channels().contains(&"dev/ci".parse().unwrap()));
    let g = Grant {
        id: "ci".into(),
        pattern: ChannelPattern::Everywhere,
        grantee: Grantee::Everyone,
        permissions: [Read].into(),
    };
    apply(&mut board, BoardAction::Grant(g.clone()));
    assert_eq!(board.decide(&BoardAction::Grant(g)), Err(BoardError::GrantExists));
    apply(&mut board, BoardAction::Revoke { grant_id: "ci".into() });
    assert_eq!(
        board.decide(&BoardAction::Revoke { grant_id: "ci".into() }),
        Err(BoardError::GrantMissing)
    );
    assert_eq!(
        board.resolve(&caller("alice"), &"dev/ci".parse().unwrap()),
        AccessDecision::default()
    );
    for invalid in ["", "/", "dev//ci", "dev/", "*", "../ci", "dev\nci"] {
        assert!(invalid.parse::<ChannelPath>().is_err());
        assert!(serde_json::from_value::<ChannelPath>(invalid.into()).is_err());
    }
}

#[test]
fn board_snapshot_payload_uses_the_generated_protobuf_state_contract() {
    let mut board = board();
    apply(
        &mut board,
        BoardAction::CreateChannel {
            path: "ops".parse().unwrap(),
        },
    );
    let state = board.snapshot_state();
    assert_eq!(
        <Board as SnapshotPayloadEncode>::encode(&board).unwrap(),
        snapshot_bytes(&board)
    );
    assert_eq!(
        <Board as SnapshotType>::snapshot_type().unwrap(),
        <state_v1::BoardStateSnapshot as SnapshotType>::snapshot_type().unwrap()
    );
    let decoded = <Board as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&snapshot_bytes(&board))).unwrap();
    assert_eq!(decoded, board);
    assert_eq!(decoded.snapshot_state(), state);
}

#[test]
fn board_snapshot_decode_rejects_domain_invalid_state() {
    let mut board = board();
    apply(
        &mut board,
        BoardAction::CreateChannel {
            path: "ops".parse().unwrap(),
        },
    );
    let mut state = board.snapshot_state().clone();
    state.channels.push(state.channels[0].clone());
    assert!(matches!(
        Board::try_from(state.clone()),
        Err(BoardStateError::Duplicate("channel"))
    ));
    assert!(serde_json::from_value::<Board>(serde_json::to_value(&state).unwrap()).is_err());
    let encoded = <state_v1::BoardStateSnapshot as SnapshotPayloadEncode>::encode(&state).unwrap();
    assert!(matches!(
        <Board as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)),
        Err(BoardSnapshotDecodeError::Domain(BoardStateError::Duplicate("channel")))
    ));
}

#[test]
fn applying_events_does_not_rebuild_the_protobuf_snapshot_each_time() {
    let mut board = Board::default();
    apply(&mut board, BoardAction::Create { name: "Perf".into() });
    assert!(board.snapshot_state().channels.is_empty());
    let name = board.name().unwrap().as_ptr();
    for index in 0..64 {
        apply(
            &mut board,
            BoardAction::CreateChannel {
                path: format!("ops/{index}").parse().unwrap(),
            },
        );
        assert!(board.state.get().is_none());
        assert_eq!(board.name().unwrap().as_ptr(), name);
    }
    assert_eq!(board.snapshot_state().channels.len(), 64);
}

#[test]
fn rejected_events_leave_the_board_and_its_snapshot_unchanged() {
    let mut board = board();
    apply(
        &mut board,
        BoardAction::CreateChannel {
            path: "ops".parse().unwrap(),
        },
    );
    let before = board.clone();
    let state = board.snapshot_state().clone();
    let invalid = [
        BoardEvent { event: None },
        board_event(v1::Created { name: "  ".to_owned() }),
        board_event(v1::Granted {
            grant: Default::default(),
        }),
    ];
    for event in &invalid {
        assert!(board.apply(event).is_err());
        assert_eq!(board, before);
        assert_eq!(board.snapshot_state(), &state);
    }
}

#[test]
fn discussion_ids_round_trip_without_accepting_other_resource_kinds() {
    let thread = "thr_01hzx3k5m7n9p1q3r5s7t9v0w2";
    let issue = thread_issue_id(thread).unwrap();
    let task = thread_task_id(thread).unwrap();
    assert!(valid_issue_id(&issue));
    assert!(valid_task_id(&task));
    assert_eq!(issue_thread_id(&issue).as_deref(), Some(thread));
    assert_eq!(task_thread_id(&task).as_deref(), Some(thread));
    for invalid in [thread, "iss_bad", "tsk_bad", "tsk-01hzx3k5m7n9p1q3r5s7t9v0w2"] {
        assert_eq!(issue_thread_id(invalid), None);
        assert_eq!(task_thread_id(invalid), None);
    }
    assert_eq!(task_thread_id(&issue), None);
    assert_eq!(issue_thread_id(&task), None);
}

#[test]
fn malformed_permits_and_queued_grants_fail_before_the_next_command() {
    let mut board = board();
    let original = board.snapshot_state().clone();
    let permit = v1::TransferPermit::default();
    let mut snapshot = original.clone();
    snapshot.transfer_permits.push(permit.clone());
    assert!(matches!(
        Board::try_from(snapshot),
        Err(BoardStateError::MissingField("permit caller"))
    ));
    assert!(matches!(
        board.apply(&board_event(v1::TransferPermitAcquired { permit: permit.into() })),
        Err(BoardStateError::MissingField("permit caller"))
    ));

    let pending = v1::AuthorizationChangePending {
        change_id: 1,
        changes: vec![board_event(v1::Granted::default())],
        ..Default::default()
    };
    let mut snapshot = original.clone();
    snapshot.last_change_id = 1;
    snapshot.pending_changes.push(pending.clone());
    assert!(matches!(
        Board::try_from(snapshot),
        Err(BoardStateError::MissingField("granted.grant"))
    ));
    assert!(matches!(
        board.apply(&board_event(pending)),
        Err(BoardStateError::MissingField("granted.grant"))
    ));
    assert_eq!(board.snapshot_state(), &original);
    assert_eq!(board.pending_changes().count(), 0);
    assert_eq!(board.outstanding_transfer_permits().count(), 0);
}
