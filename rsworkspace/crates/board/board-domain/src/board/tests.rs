use super::*;
use Permission::*;
use trogon_decider::{EventData, EventDecode, EventEncode, EventType};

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
        BoardEvent::decode(EventData::new(event_type, &bytes))
            .unwrap()
            .into_decoded(),
        Some(event)
    );
    assert!(BoardEvent::decode(EventData::new(<v1::Revoked as buffa::MessageName>::FULL_NAME, b"\0")).is_err());
    assert!(
        BoardEvent::decode(EventData::new("message.edited", b"unknown"))
            .unwrap()
            .into_decoded()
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
