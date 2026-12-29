#![allow(clippy::unwrap_used)]

use std::num::NonZeroU64;

use buffa::MessageField;
use trogon_decider::{Decider, Evolve, TestCase, WritePrecondition};
use trogon_team::{AddMember, CreateTeam, MemberId, RemoveMember, TeamError, TeamState, TeamStreamId};
use trogonai_proto::teams::{
    AgentId, MemberAdded, MemberRemoved, ProjectId, TeamCreated, TeamEvent, TeamId, TeamScope, TeamStateSnapshot,
    TenantId,
};

fn scope() -> TeamScope {
    TeamScope {
        tenant_id: MessageField::some(TenantId {
            value: "tenant-a".into(),
        }),
        project_id: MessageField::some(ProjectId {
            value: "project-a".into(),
        }),
        team_id: MessageField::some(TeamId {
            value: Some("checkout".into()),
        }),
    }
}

fn stream() -> TeamStreamId {
    TeamStreamId::try_from(scope()).unwrap()
}

fn agent(value: &str) -> AgentId {
    AgentId { value: value.into() }
}

fn member(value: &str) -> MemberId {
    MemberId::try_from(agent(value)).unwrap()
}

fn created(scope: TeamScope) -> TeamEvent {
    TeamEvent {
        event: TeamCreated {
            scope: MessageField::some(scope),
            revision: Some(1),
        }
        .into(),
    }
}

fn added(name: &str, revision: u64) -> TeamEvent {
    TeamEvent {
        event: MemberAdded {
            scope: MessageField::some(scope()),
            revision: Some(revision),
            agent_id: MessageField::some(agent(name)),
        }
        .into(),
    }
}

fn removed(name: &str, revision: u64) -> TeamEvent {
    TeamEvent {
        event: MemberRemoved {
            scope: MessageField::some(scope()),
            revision: Some(revision),
            agent_id: MessageField::some(agent(name)),
        }
        .into(),
    }
}

#[test]
fn decisions_replay_to_the_same_ordered_membership() {
    let create = CreateTeam::new(stream());
    assert_eq!(create.stream_id(), &stream());
    assert_eq!(CreateTeam::WRITE_PRECONDITION, WritePrecondition::NoStream);
    assert_eq!(AddMember::WRITE_PRECONDITION, WritePrecondition::StreamUnchanged);
    assert_eq!(RemoveMember::WRITE_PRECONDITION, WritePrecondition::StreamUnchanged);
    TestCase::<CreateTeam>::new()
        .given_no_history()
        .when(create)
        .then([created(scope())]);
    let before = [created(scope()), added("sol", 2)];
    let add = AddMember::new(stream(), NonZeroU64::new(2).unwrap(), member("ada"));
    assert_eq!(add.stream_id(), &stream());
    assert_eq!(add.member(), &member("ada"));
    let result = TestCase::<AddMember>::new()
        .given(before)
        .when(add)
        .then([added("ada", 3)]);
    let events = [created(scope()), added("sol", 2), added("ada", 3)];
    let state = TeamState::replay(&stream(), &events).unwrap();
    assert_eq!(&state, result.resulting_state());
    assert_eq!(state.as_ref().member_ids, [agent("ada"), agent("sol")]);
    let remove = RemoveMember::new(stream(), NonZeroU64::new(3).unwrap(), member("sol"));
    assert_eq!(remove.stream_id(), &stream());
    assert_eq!(remove.member(), &member("sol"));
    let snapshot = TeamStateSnapshot {
        scope: MessageField::some(scope()),
        revision: Some(4),
        member_ids: vec![agent("ada")],
    };
    TestCase::<RemoveMember>::new()
        .given(events)
        .when(remove)
        .then([removed("sol", 4)])
        .then_state(snapshot.into());
}

#[test]
fn stale_writers_cannot_restore_or_remove_a_later_membership() {
    let mut events = vec![created(scope()), added("sol", 2), removed("sol", 3)];
    TestCase::<AddMember>::new()
        .given(events.clone())
        .when(AddMember::new(stream(), NonZeroU64::MIN, member("sol")))
        .then_error(TeamError::StaleRevision);
    events.push(added("sol", 4));
    TestCase::<RemoveMember>::new()
        .given(events)
        .when(RemoveMember::new(stream(), NonZeroU64::new(2).unwrap(), member("sol")))
        .then_error(TeamError::StaleRevision);
}

#[test]
fn duplicate_and_out_of_order_commands_fail_closed() {
    TestCase::<CreateTeam>::new()
        .given([created(scope())])
        .when(CreateTeam::new(stream()))
        .then_error(TeamError::AlreadyCreated);
    TestCase::<AddMember>::new()
        .given_no_history()
        .when(AddMember::new(stream(), NonZeroU64::MIN, member("ada")))
        .then_error(TeamError::MissingTeam);
    TestCase::<AddMember>::new()
        .given([created(scope()), added("ada", 2)])
        .when(AddMember::new(stream(), NonZeroU64::new(2).unwrap(), member("ada")))
        .then_error(TeamError::AlreadyMember);
    TestCase::<RemoveMember>::new()
        .given([created(scope())])
        .when(RemoveMember::new(stream(), NonZeroU64::MIN, member("ada")))
        .then_error(TeamError::NotMember);
}

#[test]
fn scoped_replay_and_commands_reject_each_foreign_identity_component() {
    let other_tenant = TeamScope {
        tenant_id: MessageField::some(TenantId {
            value: "elsewhere".into(),
        }),
        ..scope()
    };
    let other_project = TeamScope {
        project_id: MessageField::some(ProjectId {
            value: "elsewhere".into(),
        }),
        ..scope()
    };
    let other_team = TeamScope {
        team_id: MessageField::some(TeamId {
            value: Some("elsewhere".into()),
        }),
        ..scope()
    };
    for foreign in [other_tenant, other_project, other_team] {
        let history = [created(foreign.clone())];
        assert_eq!(TeamState::replay(&stream(), &history), Err(TeamError::WrongStream));
        TestCase::<AddMember>::new()
            .given(history)
            .when(AddMember::new(stream(), NonZeroU64::MIN, member("ada")))
            .then_error(TeamError::WrongStream);
        let mixed = [
            created(scope()),
            TeamEvent {
                event: MemberAdded {
                    scope: MessageField::some(foreign),
                    revision: Some(2),
                    agent_id: MessageField::some(agent("ada")),
                }
                .into(),
            },
        ];
        assert_eq!(TeamState::replay(&stream(), &mixed), Err(TeamError::WrongStream));
    }
}

#[test]
fn typed_inputs_and_replay_reject_absent_or_empty_ids() {
    for missing in [
        TeamScope {
            tenant_id: MessageField::none(),
            ..scope()
        },
        TeamScope {
            project_id: MessageField::none(),
            ..scope()
        },
        TeamScope {
            team_id: MessageField::none(),
            ..scope()
        },
        TeamScope {
            team_id: MessageField::some(TeamId {
                value: Some(String::new()),
            }),
            ..scope()
        },
    ] {
        assert_eq!(TeamStreamId::try_from(missing.clone()), Err(TeamError::InvalidScope));
        assert_eq!(
            TeamState::replay(&stream(), &[created(missing)]),
            Err(TeamError::InvalidScope)
        );
    }
    assert_eq!(MemberId::try_from(agent("")), Err(TeamError::InvalidMember));
    for malformed in [added("", 2), removed("", 2)] {
        assert_eq!(
            TeamState::replay(&stream(), &[created(scope()), malformed]),
            Err(TeamError::InvalidMember)
        );
    }
}

#[test]
fn malformed_history_cannot_skip_or_repeat_revisions_or_members() {
    let first = created(scope());
    let wrong_genesis = TeamEvent {
        event: TeamCreated {
            scope: MessageField::some(scope()),
            revision: None,
        }
        .into(),
    };
    for (history, error) in [
        (vec![wrong_genesis], TeamError::InvalidRevision),
        (vec![TeamEvent::default()], TeamError::MissingEvent),
        (vec![added("ada", 2)], TeamError::MissingTeam),
        (vec![first.clone(), first.clone()], TeamError::AlreadyCreated),
        (vec![first.clone(), added("ada", 1)], TeamError::InvalidRevision),
        (vec![first.clone(), added("ada", 3)], TeamError::InvalidRevision),
        (vec![first.clone(), removed("ada", 2)], TeamError::NotMember),
        (vec![first, added("ada", 2), added("ada", 3)], TeamError::AlreadyMember),
    ] {
        assert_eq!(TeamState::replay(&stream(), &history), Err(error));
    }
    assert_eq!(TeamState::replay(&stream(), &[]), Ok(TeamState::default()));
}

#[test]
fn malformed_snapshots_and_revision_exhaustion_fail_before_emitting_changes() {
    for (revision, member_ids, expected) in [
        (None, vec![], TeamError::InvalidSnapshot),
        (Some(1), vec![agent("ada")], TeamError::InvalidSnapshot),
        (Some(2), vec![], TeamError::InvalidSnapshot),
        (Some(2), vec![agent("")], TeamError::InvalidSnapshot),
        (Some(3), vec![agent("ada"), agent("ada")], TeamError::InvalidSnapshot),
        (Some(3), vec![agent("sol"), agent("ada")], TeamError::InvalidSnapshot),
        (Some(u64::MAX), vec![], TeamError::InvalidRevision),
    ] {
        let snapshot = TeamStateSnapshot {
            scope: MessageField::some(scope()),
            revision,
            member_ids,
        };
        let restored = TeamState::from(snapshot);
        assert_eq!(restored.clone().evolve(&added("kit", 2)), Err(expected));
        let expected_revision = revision.and_then(NonZeroU64::new).unwrap_or(NonZeroU64::MIN);
        TestCase::<AddMember>::new()
            .given_state(restored)
            .when(AddMember::new(stream(), expected_revision, member("kit")))
            .then_error(expected);
    }
}

#[test]
fn only_removals_can_follow_the_last_admission_on_decision_and_replay() {
    let limit = TeamState::LAST_ADDITION_REVISION;
    let before = TeamState::from(TeamStateSnapshot {
        scope: MessageField::some(scope()),
        revision: Some(limit - 1),
        member_ids: vec![agent("ada")],
    });
    let last = before.evolve(&added("sol", limit)).unwrap();
    TestCase::<AddMember>::new()
        .given_state(last.clone())
        .when(AddMember::new(stream(), NonZeroU64::new(limit).unwrap(), member("kit")))
        .then_error(TeamError::HistoryLimit);
    assert_eq!(
        last.clone().evolve(&added("kit", limit + 1)),
        Err(TeamError::HistoryLimit)
    );
    let one = last.evolve(&removed("sol", limit + 1)).unwrap();
    assert_eq!(
        one.clone().evolve(&added("sol", limit + 2)),
        Err(TeamError::HistoryLimit)
    );
    let empty = one.evolve(&removed("ada", limit + 2)).unwrap();
    assert!(empty.as_ref().member_ids.is_empty());
    assert_eq!(empty.evolve(&added("kit", limit + 3)), Err(TeamError::HistoryLimit));
}
