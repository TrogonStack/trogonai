#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::num::NonZeroU64;

use trogon_decider::testing::assert_round_trips;
use trogon_decider::{Decider, Evolve, TestCase, WritePrecondition};
use trogon_team::{
    AgentId, Budget, CapabilityId, GrantOperatorRole, GrantOperatorRoleParams, OperatorId, OperatorRoleGranted,
    OperatorRoleReduced, OperatorRoleRevoked, PolicyIssuerId, PublishRoleCeiling, PublishRoleCeilingParams,
    ROLE_POLICY_HISTORY_LIMIT, ReduceOperatorRole, ReduceOperatorRoleParams, RevokeOperatorRole,
    RevokeOperatorRoleParams, RevokeRoleCeiling, RevokeRoleCeilingParams, RoleCeilingPublished, RoleCeilingRevoked,
    RoleId, RolePolicyActor, RolePolicyError, RolePolicyEvent, RolePolicyPhase, RolePolicyScope, RolePolicyState,
    RolePolicyStreamId, UnixMillis,
};

fn stream() -> RolePolicyStreamId {
    RolePolicyStreamId::try_from(
        RolePolicyScope::new("tenant", "shop", "checkout", AgentId::new("kit").unwrap(), 3).unwrap(),
    )
    .unwrap()
}

fn issuer() -> PolicyIssuerId {
    PolicyIssuerId::new("policy-owner").unwrap()
}

fn operator() -> OperatorId {
    OperatorId::new("project-admin").unwrap()
}

fn roles(values: &[&str]) -> BTreeSet<RoleId> {
    values.iter().map(|value| RoleId::new(*value).unwrap()).collect()
}

fn caps(values: &[&str]) -> BTreeSet<CapabilityId> {
    values.iter().map(|value| CapabilityId::new(*value).unwrap()).collect()
}

fn publish_cmd() -> PublishRoleCeiling {
    PublishRoleCeiling::new(PublishRoleCeilingParams {
        stream: stream(),
        issuer: issuer(),
        roles: roles(&["tester", "reviewer"]),
        capabilities: caps(&["payments.test", "payments.review"]),
        claim_capacity: Budget::new(10),
        now: UnixMillis::new(100),
        expires_at: UnixMillis::new(1_000),
    })
}

fn published() -> RolePolicyEvent {
    RolePolicyEvent::CeilingPublished(RoleCeilingPublished {
        scope: stream().scope().clone(),
        revision: 1,
        issuer: issuer(),
        roles: roles(&["tester", "reviewer"]),
        capabilities: caps(&["payments.test", "payments.review"]),
        claim_capacity: Budget::new(10),
        expires_at: UnixMillis::new(1_000),
        decided_at: UnixMillis::new(100),
    })
}

fn grant_cmd(revision: u64) -> GrantOperatorRole {
    GrantOperatorRole::new(GrantOperatorRoleParams {
        stream: stream(),
        expected_revision: NonZeroU64::new(revision).unwrap(),
        operator: operator(),
        roles: roles(&["tester"]),
        capabilities: caps(&["payments.test"]),
        claim_capacity: Budget::new(5),
        now: UnixMillis::new(200),
        expires_at: UnixMillis::new(800),
    })
}

fn granted(revision: u64) -> RolePolicyEvent {
    RolePolicyEvent::RoleGranted(OperatorRoleGranted {
        scope: stream().scope().clone(),
        revision,
        issuer: issuer(),
        operator: operator(),
        roles: roles(&["tester"]),
        capabilities: caps(&["payments.test"]),
        claim_capacity: Budget::new(5),
        expires_at: UnixMillis::new(800),
        decided_at: UnixMillis::new(200),
    })
}

fn reduce_cmd(revision: u64) -> ReduceOperatorRole {
    ReduceOperatorRole::new(ReduceOperatorRoleParams {
        stream: stream(),
        expected_revision: NonZeroU64::new(revision).unwrap(),
        operator: operator(),
        roles: roles(&["tester"]),
        capabilities: caps(&["payments.test"]),
        claim_capacity: Budget::new(2),
        now: UnixMillis::new(300),
        expires_at: UnixMillis::new(700),
    })
}

fn reduced(revision: u64) -> RolePolicyEvent {
    RolePolicyEvent::RoleReduced(OperatorRoleReduced {
        scope: stream().scope().clone(),
        revision,
        issuer: issuer(),
        operator: operator(),
        roles: roles(&["tester"]),
        capabilities: caps(&["payments.test"]),
        claim_capacity: Budget::new(2),
        expires_at: UnixMillis::new(700),
        decided_at: UnixMillis::new(300),
    })
}

fn revoke_grant_cmd(revision: u64, actor: RolePolicyActor) -> RevokeOperatorRole {
    RevokeOperatorRole::new(RevokeOperatorRoleParams {
        stream: stream(),
        expected_revision: NonZeroU64::new(revision).unwrap(),
        actor,
        now: UnixMillis::new(400),
    })
}

fn revoked_grant(revision: u64, actor: RolePolicyActor) -> RolePolicyEvent {
    RolePolicyEvent::RoleRevoked(OperatorRoleRevoked {
        scope: stream().scope().clone(),
        revision,
        issuer: issuer(),
        operator: operator(),
        actor,
        decided_at: UnixMillis::new(400),
    })
}

#[test]
fn publishes_ceiling_then_grants_and_reduces_within_bounds() {
    TestCase::<PublishRoleCeiling>::new()
        .given_no_history()
        .when(publish_cmd())
        .then([published()]);

    TestCase::<GrantOperatorRole>::new()
        .given([published()])
        .when(grant_cmd(1))
        .then([granted(2)]);

    TestCase::<ReduceOperatorRole>::new()
        .given([published(), granted(2)])
        .when(reduce_cmd(2))
        .then([reduced(3)]);

    let state = RolePolicyState::replay(&stream(), &[published(), granted(2), reduced(3)]).unwrap();
    assert!(matches!(
        state.phase(),
        RolePolicyPhase::Bound {
            grant: Some(grant),
            ..
        } if grant.claim_capacity == Budget::new(2) && grant.expires_at == UnixMillis::new(700)
    ));
    assert_eq!(state.revision(), Some(3));
}

#[test]
fn exact_scope_roles_capabilities_expiry_and_capacity_are_enforced() {
    let foreign = GrantOperatorRole::new(GrantOperatorRoleParams {
        stream: RolePolicyStreamId::try_from(
            RolePolicyScope::new("tenant", "shop", "other-team", AgentId::new("kit").unwrap(), 3).unwrap(),
        )
        .unwrap(),
        expected_revision: NonZeroU64::new(1).unwrap(),
        operator: operator(),
        roles: roles(&["tester"]),
        capabilities: caps(&["payments.test"]),
        claim_capacity: Budget::new(5),
        now: UnixMillis::new(200),
        expires_at: UnixMillis::new(800),
    });
    TestCase::<GrantOperatorRole>::new()
        .given([published()])
        .when(foreign)
        .then_error(RolePolicyError::WrongStream);

    TestCase::<GrantOperatorRole>::new()
        .given([published()])
        .when(GrantOperatorRole::new(GrantOperatorRoleParams {
            stream: stream(),
            expected_revision: NonZeroU64::new(1).unwrap(),
            operator: operator(),
            roles: roles(&["owner"]),
            capabilities: caps(&["payments.test"]),
            claim_capacity: Budget::new(5),
            now: UnixMillis::new(200),
            expires_at: UnixMillis::new(800),
        }))
        .then_error(RolePolicyError::AboveCeiling);

    TestCase::<GrantOperatorRole>::new()
        .given([published()])
        .when(GrantOperatorRole::new(GrantOperatorRoleParams {
            stream: stream(),
            expected_revision: NonZeroU64::new(1).unwrap(),
            operator: operator(),
            roles: roles(&["tester"]),
            capabilities: caps(&["forged-skill"]),
            claim_capacity: Budget::new(5),
            now: UnixMillis::new(200),
            expires_at: UnixMillis::new(800),
        }))
        .then_error(RolePolicyError::AboveCeiling);

    TestCase::<GrantOperatorRole>::new()
        .given([published()])
        .when(GrantOperatorRole::new(GrantOperatorRoleParams {
            stream: stream(),
            expected_revision: NonZeroU64::new(1).unwrap(),
            operator: operator(),
            roles: roles(&["tester"]),
            capabilities: caps(&["payments.test"]),
            claim_capacity: Budget::new(11),
            now: UnixMillis::new(200),
            expires_at: UnixMillis::new(800),
        }))
        .then_error(RolePolicyError::AboveCeiling);

    TestCase::<GrantOperatorRole>::new()
        .given([published()])
        .when(GrantOperatorRole::new(GrantOperatorRoleParams {
            stream: stream(),
            expected_revision: NonZeroU64::new(1).unwrap(),
            operator: operator(),
            roles: roles(&["tester"]),
            capabilities: caps(&["payments.test"]),
            claim_capacity: Budget::new(5),
            now: UnixMillis::new(200),
            expires_at: UnixMillis::new(1_001),
        }))
        .then_error(RolePolicyError::AboveCeiling);

    TestCase::<GrantOperatorRole>::new()
        .given([published()])
        .when(GrantOperatorRole::new(GrantOperatorRoleParams {
            stream: stream(),
            expected_revision: NonZeroU64::new(1).unwrap(),
            operator: operator(),
            roles: roles(&["tester"]),
            capabilities: caps(&["payments.test"]),
            claim_capacity: Budget::new(5),
            now: UnixMillis::new(800),
            expires_at: UnixMillis::new(800),
        }))
        .then_error(RolePolicyError::InvalidExpiry);
}

#[test]
fn issuer_and_operator_must_be_distinct_and_audit_facts_name_both() {
    TestCase::<GrantOperatorRole>::new()
        .given([published()])
        .when(GrantOperatorRole::new(GrantOperatorRoleParams {
            stream: stream(),
            expected_revision: NonZeroU64::MIN,
            operator: OperatorId::new(issuer().as_str()).unwrap(),
            roles: roles(&["tester"]),
            capabilities: caps(&["payments.test"]),
            claim_capacity: Budget::new(5),
            now: UnixMillis::new(200),
            expires_at: UnixMillis::new(800),
        }))
        .then_error(RolePolicyError::IdentityConflict);

    match granted(2) {
        RolePolicyEvent::RoleGranted(fact) => {
            assert_eq!(fact.issuer, issuer());
            assert_eq!(fact.operator, operator());
            assert_ne!(fact.issuer.as_str(), fact.operator.as_str());
            assert_eq!(fact.roles, roles(&["tester"]));
            assert_eq!(fact.claim_capacity, Budget::new(5));
        }
        other => panic!("expected grant audit fact, got {other:?}"),
    }
}

#[test]
fn refuses_elevation_and_stale_revision_replay_after_revoke() {
    TestCase::<ReduceOperatorRole>::new()
        .given([published(), granted(2)])
        .when(ReduceOperatorRole::new(ReduceOperatorRoleParams {
            stream: stream(),
            expected_revision: NonZeroU64::new(2).unwrap(),
            operator: operator(),
            roles: roles(&["tester", "reviewer"]),
            capabilities: caps(&["payments.test"]),
            claim_capacity: Budget::new(5),
            now: UnixMillis::new(300),
            expires_at: UnixMillis::new(800),
        }))
        .then_error(RolePolicyError::Elevation);

    TestCase::<RevokeOperatorRole>::new()
        .given([published(), granted(2)])
        .when(revoke_grant_cmd(2, RolePolicyActor::Operator(operator())))
        .then([revoked_grant(3, RolePolicyActor::Operator(operator()))]);

    let after_revoke = RolePolicyState::replay(
        &stream(),
        &[
            published(),
            granted(2),
            revoked_grant(3, RolePolicyActor::Issuer(issuer())),
        ],
    )
    .unwrap();
    assert!(after_revoke.grant().is_none());

    TestCase::<GrantOperatorRole>::new()
        .given([
            published(),
            granted(2),
            revoked_grant(3, RolePolicyActor::Issuer(issuer())),
        ])
        .when(grant_cmd(2))
        .then_error(RolePolicyError::StaleRevision);

    TestCase::<ReduceOperatorRole>::new()
        .given([
            published(),
            granted(2),
            revoked_grant(3, RolePolicyActor::Issuer(issuer())),
        ])
        .when(reduce_cmd(2))
        .then_error(RolePolicyError::StaleRevision);

    TestCase::<RevokeOperatorRole>::new()
        .given([
            published(),
            granted(2),
            revoked_grant(3, RolePolicyActor::Issuer(issuer())),
        ])
        .when(revoke_grant_cmd(2, RolePolicyActor::Operator(operator())))
        .then_error(RolePolicyError::StaleRevision);

    TestCase::<GrantOperatorRole>::new()
        .given([
            published(),
            granted(2),
            revoked_grant(3, RolePolicyActor::Issuer(issuer())),
        ])
        .when(grant_cmd(3))
        .then([granted(4)]);
}

#[test]
fn ceiling_revoke_blocks_stale_grant_replay() {
    let ceiling_revoked = RolePolicyEvent::CeilingRevoked(RoleCeilingRevoked {
        scope: stream().scope().clone(),
        revision: 3,
        issuer: issuer(),
        decided_at: UnixMillis::new(500),
    });

    TestCase::<RevokeRoleCeiling>::new()
        .given([published(), granted(2)])
        .when(RevokeRoleCeiling::new(RevokeRoleCeilingParams {
            stream: stream(),
            expected_revision: NonZeroU64::new(2).unwrap(),
            issuer: issuer(),
            now: UnixMillis::new(500),
        }))
        .then([ceiling_revoked.clone()]);

    let closed = RolePolicyState::replay(&stream(), &[published(), granted(2), ceiling_revoked]).unwrap();
    assert!(matches!(closed.phase(), RolePolicyPhase::CeilingRevoked { .. }));

    TestCase::<GrantOperatorRole>::new()
        .given([
            published(),
            granted(2),
            RolePolicyEvent::CeilingRevoked(RoleCeilingRevoked {
                scope: stream().scope().clone(),
                revision: 3,
                issuer: issuer(),
                decided_at: UnixMillis::new(500),
            }),
        ])
        .when(grant_cmd(2))
        .then_error(RolePolicyError::StaleRevision);

    TestCase::<GrantOperatorRole>::new()
        .given([
            published(),
            granted(2),
            RolePolicyEvent::CeilingRevoked(RoleCeilingRevoked {
                scope: stream().scope().clone(),
                revision: 3,
                issuer: issuer(),
                decided_at: UnixMillis::new(500),
            }),
        ])
        .when(grant_cmd(3))
        .then_error(RolePolicyError::CeilingRevoked);

    TestCase::<PublishRoleCeiling>::new()
        .given([
            published(),
            granted(2),
            RolePolicyEvent::CeilingRevoked(RoleCeilingRevoked {
                scope: stream().scope().clone(),
                revision: 3,
                issuer: issuer(),
                decided_at: UnixMillis::new(500),
            }),
        ])
        .when(publish_cmd())
        .then_error(RolePolicyError::CeilingRevoked);
}

#[test]
fn events_round_trip_and_preconditions_match_work_style() {
    assert_eq!(
        PublishRoleCeiling::WRITE_PRECONDITION,
        WritePrecondition::StreamUnchanged
    );
    assert_eq!(
        GrantOperatorRole::WRITE_PRECONDITION,
        WritePrecondition::StreamUnchanged
    );

    for event in [
        published(),
        granted(2),
        reduced(3),
        revoked_grant(4, RolePolicyActor::Issuer(issuer())),
        RolePolicyEvent::CeilingRevoked(RoleCeilingRevoked {
            scope: stream().scope().clone(),
            revision: 5,
            issuer: issuer(),
            decided_at: UnixMillis::new(500),
        }),
    ] {
        assert_round_trips(event);
    }
}

#[test]
fn zero_agent_revision_and_empty_scope_are_rejected() {
    assert_eq!(
        RolePolicyScope::new("tenant", "shop", "checkout", AgentId::new("kit").unwrap(), 0),
        Err(RolePolicyError::InvalidAgentRevision)
    );
    assert_eq!(
        RolePolicyScope::new("", "shop", "checkout", AgentId::new("kit").unwrap(), 1),
        Err(RolePolicyError::InvalidScope)
    );
}

#[test]
fn deserialize_rejects_blank_issuer_operator_and_scope_ids() {
    assert!(serde_json::from_str::<PolicyIssuerId>("\"\"").is_err());
    assert!(serde_json::from_str::<OperatorId>("\"\"").is_err());
    assert!(
        serde_json::from_str::<RolePolicyScope>(
            r#"{"tenant_id":"","project_id":"shop","team_id":"checkout","agent_id":"kit","agent_revision":3}"#,
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<RolePolicyScope>(
            r#"{"tenant_id":"tenant","project_id":"","team_id":"checkout","agent_id":"kit","agent_revision":3}"#,
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<RolePolicyScope>(
            r#"{"tenant_id":"tenant","project_id":"shop","team_id":"","agent_id":"kit","agent_revision":3}"#,
        )
        .is_err()
    );
}

#[test]
fn stream_id_encodes_revision_once() {
    let key = stream().to_string();
    assert_eq!(key, "role-policy:6:4:8:3:3:tenantshopcheckoutkit");
}

#[test]
fn replay_rejects_forged_over_capacity_grants_and_invalid_reductions() {
    let forged_grant = RolePolicyEvent::RoleGranted(OperatorRoleGranted {
        scope: stream().scope().clone(),
        revision: 2,
        issuer: issuer(),
        operator: operator(),
        roles: roles(&["tester"]),
        capabilities: caps(&["payments.test"]),
        claim_capacity: Budget::new(11),
        expires_at: UnixMillis::new(800),
        decided_at: UnixMillis::new(200),
    });
    assert_eq!(
        RolePolicyState::replay(&stream(), &[published(), forged_grant]),
        Err(RolePolicyError::AboveCeiling)
    );

    let elevated = RolePolicyEvent::RoleReduced(OperatorRoleReduced {
        scope: stream().scope().clone(),
        revision: 3,
        issuer: issuer(),
        operator: operator(),
        roles: roles(&["tester", "reviewer"]),
        capabilities: caps(&["payments.test"]),
        claim_capacity: Budget::new(5),
        expires_at: UnixMillis::new(800),
        decided_at: UnixMillis::new(300),
    });
    assert_eq!(
        RolePolicyState::replay(&stream(), &[published(), granted(2), elevated]),
        Err(RolePolicyError::Elevation)
    );

    let swapped_operator = RolePolicyEvent::RoleReduced(OperatorRoleReduced {
        scope: stream().scope().clone(),
        revision: 3,
        issuer: issuer(),
        operator: OperatorId::new("other-admin").unwrap(),
        roles: roles(&["tester"]),
        capabilities: caps(&["payments.test"]),
        claim_capacity: Budget::new(2),
        expires_at: UnixMillis::new(700),
        decided_at: UnixMillis::new(300),
    });
    assert_eq!(
        RolePolicyState::replay(&stream(), &[published(), granted(2), swapped_operator]),
        Err(RolePolicyError::IdentityConflict)
    );
}

#[test]
fn replay_rejects_wrong_revoker_and_issuer_mismatches() {
    let wrong_operator = RolePolicyEvent::RoleRevoked(OperatorRoleRevoked {
        scope: stream().scope().clone(),
        revision: 3,
        issuer: issuer(),
        operator: operator(),
        actor: RolePolicyActor::Operator(OperatorId::new("intruder").unwrap()),
        decided_at: UnixMillis::new(400),
    });
    assert_eq!(
        RolePolicyState::replay(&stream(), &[published(), granted(2), wrong_operator]),
        Err(RolePolicyError::IdentityConflict)
    );

    let wrong_issuer = RolePolicyEvent::RoleRevoked(OperatorRoleRevoked {
        scope: stream().scope().clone(),
        revision: 3,
        issuer: issuer(),
        operator: operator(),
        actor: RolePolicyActor::Issuer(PolicyIssuerId::new("impostor").unwrap()),
        decided_at: UnixMillis::new(400),
    });
    assert_eq!(
        RolePolicyState::replay(&stream(), &[published(), granted(2), wrong_issuer]),
        Err(RolePolicyError::WrongIssuer)
    );

    let forged_issuer_on_grant = RolePolicyEvent::RoleGranted(OperatorRoleGranted {
        scope: stream().scope().clone(),
        revision: 2,
        issuer: PolicyIssuerId::new("impostor").unwrap(),
        operator: operator(),
        roles: roles(&["tester"]),
        capabilities: caps(&["payments.test"]),
        claim_capacity: Budget::new(5),
        expires_at: UnixMillis::new(800),
        decided_at: UnixMillis::new(200),
    });
    assert_eq!(
        RolePolicyState::default()
            .evolve(&published())
            .unwrap()
            .evolve(&forged_issuer_on_grant),
        Err(RolePolicyError::EventMismatch)
    );
}

#[test]
fn replay_rejects_empty_role_and_capability_keys_in_ceiling_evidence() {
    for field in ["roles", "capabilities"] {
        let mut encoded = serde_json::to_value(published()).unwrap();
        encoded["payload"][field] = serde_json::json!([""]);
        if let Ok(event) = serde_json::from_value::<RolePolicyEvent>(encoded) {
            assert_eq!(
                RolePolicyState::replay(&stream(), &[event]),
                Err(RolePolicyError::InvalidId)
            );
        }
    }
}

/// Publish, then alternate grant/revoke. Even revisions hold a live grant; odd ones do not.
fn history_until(revision: u64) -> Vec<RolePolicyEvent> {
    let limit = ROLE_POLICY_HISTORY_LIMIT.get();
    assert!((1..=limit).contains(&revision));
    let mut history = Vec::with_capacity(revision as usize);
    history.push(published());
    for rev in 2..=revision {
        if rev % 2 == 0 {
            history.push(granted(rev));
        } else {
            history.push(revoked_grant(rev, RolePolicyActor::Issuer(issuer())));
        }
    }
    history
}

fn revoke_ceiling_cmd(revision: u64) -> RevokeRoleCeiling {
    RevokeRoleCeiling::new(RevokeRoleCeilingParams {
        stream: stream(),
        expected_revision: NonZeroU64::new(revision).unwrap(),
        issuer: issuer(),
        now: UnixMillis::new(500),
    })
}

fn ceiling_revoked(revision: u64) -> RolePolicyEvent {
    RolePolicyEvent::CeilingRevoked(RoleCeilingRevoked {
        scope: stream().scope().clone(),
        revision,
        issuer: issuer(),
        decided_at: UnixMillis::new(500),
    })
}

#[test]
fn history_limit_keeps_grants_revocable_and_allows_direct_ceiling_closure() {
    let limit = ROLE_POLICY_HISTORY_LIMIT.get();
    let before_last_grant = history_until(limit - 3);

    TestCase::<GrantOperatorRole>::new()
        .given(before_last_grant.iter().cloned())
        .when(grant_cmd(limit - 3))
        .then([granted(limit - 2)]);

    let with_last_grant = {
        let mut history = before_last_grant.clone();
        history.push(granted(limit - 2));
        history
    };

    TestCase::<RevokeOperatorRole>::new()
        .given(with_last_grant.iter().cloned())
        .when(revoke_grant_cmd(limit - 2, RolePolicyActor::Operator(operator())))
        .then([revoked_grant(limit - 1, RolePolicyActor::Operator(operator()))]);

    TestCase::<RevokeRoleCeiling>::new()
        .given(with_last_grant.iter().cloned())
        .when(revoke_ceiling_cmd(limit - 2))
        .then([ceiling_revoked(limit - 1)]);

    let after_grant_revoke = {
        let mut history = with_last_grant.clone();
        history.push(revoked_grant(limit - 1, RolePolicyActor::Issuer(issuer())));
        history
    };
    TestCase::<RevokeRoleCeiling>::new()
        .given(after_grant_revoke.iter().cloned())
        .when(revoke_ceiling_cmd(limit - 1))
        .then([ceiling_revoked(limit)]);

    let closed = {
        let mut history = after_grant_revoke;
        history.push(ceiling_revoked(limit));
        history
    };
    let exhausted = RolePolicyState::replay(&stream(), &closed).unwrap();
    assert!(matches!(exhausted.phase(), RolePolicyPhase::CeilingRevoked { .. }));
    assert!(exhausted.grant().is_none());
    assert_eq!(exhausted.revision(), Some(limit));
}

#[test]
fn history_limit_rejects_grant_or_reduce_that_would_trap_a_live_grant() {
    let limit = ROLE_POLICY_HISTORY_LIMIT.get();
    let at_limit_minus_one = history_until(limit - 1);
    assert!(
        RolePolicyState::replay(&stream(), &at_limit_minus_one)
            .unwrap()
            .grant()
            .is_none()
    );

    TestCase::<GrantOperatorRole>::new()
        .given(at_limit_minus_one.iter().cloned())
        .when(grant_cmd(limit - 1))
        .then_error(RolePolicyError::HistoryLimit);

    let with_grant = history_until(limit - 2);
    assert!(
        RolePolicyState::replay(&stream(), &with_grant)
            .unwrap()
            .grant()
            .is_some()
    );

    TestCase::<ReduceOperatorRole>::new()
        .given(with_grant.iter().cloned())
        .when(reduce_cmd(limit - 2))
        .then_error(RolePolicyError::HistoryLimit);

    TestCase::<GrantOperatorRole>::new()
        .given(with_grant.iter().cloned())
        .when(grant_cmd(limit - 3))
        .then_error(RolePolicyError::StaleRevision);

    let forged_grant_at_limit = {
        let mut history = at_limit_minus_one;
        history.push(granted(limit));
        history
    };
    assert_eq!(
        RolePolicyState::replay(&stream(), &forged_grant_at_limit),
        Err(RolePolicyError::HistoryLimit)
    );
}
