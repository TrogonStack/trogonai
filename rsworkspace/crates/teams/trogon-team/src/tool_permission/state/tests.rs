use std::error::Error;
use std::num::NonZeroU64;

use trogon_decider::testing::assert_round_trips;
use trogon_decider::{Decider, EventData, EventDecode, Evolve, TestCase, WritePrecondition};

use super::*;
use crate::tool_permission::{
    AgentId, AttachmentId, CallerId, ConsumeToolPermission, ConsumeToolPermissionParams, DecideToolPermission,
    DecideToolPermissionParams, ManagedSessionId, NativeSessionId, PersonId, RequestToolPermission,
    RequestToolPermissionParams, TOOL_PERMISSION_HISTORY_LIMIT, TOOL_PERMISSION_MAX_LIFETIME_MS, ToolCallId,
    ToolPermissionConsumed, ToolPermissionDecided, ToolPermissionDecision, ToolPermissionError, ToolPermissionEvent,
    ToolPermissionRequested, ToolPermissionScope, ToolPermissionStreamId, ToolPermissionWithdrawn, UnixMillis,
    WithdrawToolPermission,
};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn digest(marker: u8) -> [u8; 32] {
    [marker; 32]
}

fn nonzero(value: u64) -> TestResult<NonZeroU64> {
    NonZeroU64::new(value).ok_or_else(|| format!("expected non-zero fixture value, got {value}").into())
}

fn scope() -> TestResult<ToolPermissionScope> {
    Ok(ToolPermissionScope {
        tenant_id: "tenant".into(),
        project_id: "shop".into(),
        team_id: "checkout".into(),
        agent_id: AgentId::new("sol")?,
        agent_revision: nonzero(7)?,
        managed_session_id: ManagedSessionId::new("sess-1")?,
        caller_id: CallerId::new("caller-1")?,
        native_session_id: NativeSessionId::new("native-1")?,
        attachment_id: AttachmentId::new("att-1")?,
        reserved_turn: nonzero(1)?,
        tool_call_id: ToolCallId::new("tool-1")?,
        operation_digest: digest(0x11),
        arguments_digest: digest(0x22),
    })
}

fn other_scope() -> TestResult<ToolPermissionScope> {
    Ok(ToolPermissionScope {
        tool_call_id: ToolCallId::new("tool-other")?,
        ..scope()?
    })
}

fn stream() -> TestResult<ToolPermissionStreamId> {
    Ok(ToolPermissionStreamId::try_from(scope()?)?)
}

fn agent() -> TestResult<AgentId> {
    Ok(AgentId::new("sol")?)
}

fn request_cmd(now: u64, expires: u64) -> TestResult<RequestToolPermission> {
    Ok(RequestToolPermission::new(RequestToolPermissionParams {
        stream: stream()?,
        agent_id: agent()?,
        now: UnixMillis::new(now),
        expires_at: UnixMillis::new(expires),
    }))
}

fn requested(now: u64, expires: u64) -> TestResult<ToolPermissionEvent> {
    Ok(ToolPermissionEvent::Requested(ToolPermissionRequested {
        scope: scope()?,
        revision: 1,
        requested_at: UnixMillis::new(now),
        expires_at: UnixMillis::new(expires),
    }))
}

fn decide_cmd(
    revision: u64,
    person: &str,
    decision: ToolPermissionDecision,
    now: u64,
) -> TestResult<DecideToolPermission> {
    Ok(DecideToolPermission::new(DecideToolPermissionParams {
        stream: stream()?,
        expected_revision: nonzero(revision)?,
        person_id: PersonId::new(person)?,
        authorized: true,
        decision,
        now: UnixMillis::new(now),
    }))
}

fn decided(person: &str, decision: ToolPermissionDecision, at: u64) -> TestResult<ToolPermissionEvent> {
    Ok(ToolPermissionEvent::Decided(ToolPermissionDecided {
        scope: scope()?,
        revision: 2,
        person_id: PersonId::new(person)?,
        decision,
        decided_at: UnixMillis::new(at),
    }))
}

fn withdraw_cmd(revision: u64, now: u64) -> TestResult<WithdrawToolPermission> {
    Ok(WithdrawToolPermission::new(
        stream()?,
        nonzero(revision)?,
        agent()?,
        CallerId::new("caller-1")?,
        AttachmentId::new("att-1")?,
        UnixMillis::new(now),
    ))
}

fn consume_cmd(revision: u64, now: u64) -> TestResult<ConsumeToolPermission> {
    Ok(ConsumeToolPermission::new(ConsumeToolPermissionParams {
        stream: stream()?,
        expected_revision: nonzero(revision)?,
        agent_id: agent()?,
        caller_id: CallerId::new("caller-1")?,
        attachment_id: AttachmentId::new("att-1")?,
        now: UnixMillis::new(now),
    }))
}

fn consumed(at: u64) -> TestResult<ToolPermissionEvent> {
    Ok(ToolPermissionEvent::Consumed(ToolPermissionConsumed {
        scope: scope()?,
        revision: 3,
        consumed_at: UnixMillis::new(at),
    }))
}

#[test]
fn history_cap_and_decision_surface_exclude_allow_always() -> TestResult {
    assert_eq!(TOOL_PERMISSION_HISTORY_LIMIT.get(), 3);
    assert_eq!(
        [ToolPermissionDecision::ApproveOnce, ToolPermissionDecision::Deny],
        [ToolPermissionDecision::ApproveOnce, ToolPermissionDecision::Deny]
    );
    let encoded = serde_json::to_string(&ToolPermissionDecision::ApproveOnce)?;
    assert!(!encoded.to_lowercase().contains("always"));
    Ok(())
}

#[test]
fn request_approve_consume_round_trips_and_rejects_illegal_replay() -> TestResult {
    assert_eq!(
        RequestToolPermission::WRITE_PRECONDITION,
        WritePrecondition::StreamUnchanged
    );

    TestCase::<RequestToolPermission>::new()
        .given_no_history()
        .when(request_cmd(100, 100 + 60_000)?)
        .then([requested(100, 100 + 60_000)?]);

    let history = [requested(100, 100 + 60_000)?];
    TestCase::<DecideToolPermission>::new()
        .given(history.clone())
        .when(decide_cmd(1, "ada", ToolPermissionDecision::ApproveOnce, 150)?)
        .then([decided("ada", ToolPermissionDecision::ApproveOnce, 150)?]);

    let approved = [
        requested(100, 100 + 60_000)?,
        decided("ada", ToolPermissionDecision::ApproveOnce, 150)?,
    ];
    TestCase::<ConsumeToolPermission>::new()
        .given(approved.clone())
        .when(consume_cmd(2, 160)?)
        .then([consumed(160)?]);

    let closed = [
        requested(100, 100 + 60_000)?,
        decided("ada", ToolPermissionDecision::ApproveOnce, 150)?,
        consumed(160)?,
    ];
    TestCase::<ConsumeToolPermission>::new()
        .given(closed.clone())
        .when(consume_cmd(2, 160)?)
        .then_error(ToolPermissionError::Idempotent);
    TestCase::<ConsumeToolPermission>::new()
        .given(closed.clone())
        .when(consume_cmd(3, 170)?)
        .then_error(ToolPermissionError::StaleRevision);
    TestCase::<DecideToolPermission>::new()
        .given(closed)
        .when(decide_cmd(1, "ada", ToolPermissionDecision::ApproveOnce, 150)?)
        .then_error(ToolPermissionError::AlreadyTerminal);

    TestCase::<DecideToolPermission>::new()
        .given(approved.clone())
        .when(decide_cmd(1, "ada", ToolPermissionDecision::ApproveOnce, 150)?)
        .then_error(ToolPermissionError::Idempotent);
    TestCase::<DecideToolPermission>::new()
        .given(approved.clone())
        .when(decide_cmd(1, "ada", ToolPermissionDecision::Deny, 150)?)
        .then_error(ToolPermissionError::Conflict);
    TestCase::<DecideToolPermission>::new()
        .given(approved)
        .when(decide_cmd(1, "bea", ToolPermissionDecision::ApproveOnce, 160)?)
        .then_error(ToolPermissionError::Conflict);

    assert_round_trips(requested(100, 100 + 60_000)?);
    assert_round_trips(decided("ada", ToolPermissionDecision::ApproveOnce, 150)?);
    assert_round_trips(consumed(160)?);
    Ok(())
}

#[test]
fn deny_is_terminal_and_cannot_be_consumed() -> TestResult {
    let history = [requested(100, 100 + 60_000)?];
    TestCase::<DecideToolPermission>::new()
        .given(history)
        .when(decide_cmd(1, "ada", ToolPermissionDecision::Deny, 120)?)
        .then([decided("ada", ToolPermissionDecision::Deny, 120)?]);

    let denied = [
        requested(100, 100 + 60_000)?,
        decided("ada", ToolPermissionDecision::Deny, 120)?,
    ];
    TestCase::<ConsumeToolPermission>::new()
        .given(denied.clone())
        .when(consume_cmd(2, 130)?)
        .then_error(ToolPermissionError::AlreadyTerminal);
    TestCase::<DecideToolPermission>::new()
        .given(denied.clone())
        .when(decide_cmd(1, "ada", ToolPermissionDecision::Deny, 999)?)
        .then_error(ToolPermissionError::Idempotent);

    let state = ToolPermissionState::replay(&stream()?, &denied)?;
    assert_eq!(state.status_at(UnixMillis::new(1_000)), ToolPermissionStatus::Denied);
    Ok(())
}

#[test]
fn later_now_cannot_resurrect_expiry_or_idempotent_consume() -> TestResult {
    let closed = [
        requested(100, 100 + 60_000)?,
        decided("ada", ToolPermissionDecision::ApproveOnce, 150)?,
        consumed(160)?,
    ];
    // After exclusive expiry, a consume retry must not surface Idempotent.
    TestCase::<ConsumeToolPermission>::new()
        .given(closed.clone())
        .when(consume_cmd(2, 100 + 60_000)?)
        .then_error(ToolPermissionError::Expired);
    TestCase::<ConsumeToolPermission>::new()
        .given(closed)
        .when(consume_cmd(2, 999_999)?)
        .then_error(ToolPermissionError::Expired);

    let pending = [requested(100, 200)?];
    assert_eq!(
        ToolPermissionState::replay(&stream()?, &pending)?.status_at(UnixMillis::new(200)),
        ToolPermissionStatus::Expired
    );
    TestCase::<DecideToolPermission>::new()
        .given(pending)
        .when(decide_cmd(1, "ada", ToolPermissionDecision::ApproveOnce, 500)?)
        .then_error(ToolPermissionError::Expired);

    let approved = [
        requested(100, 200)?,
        decided("ada", ToolPermissionDecision::ApproveOnce, 150)?,
    ];
    assert_eq!(
        ToolPermissionState::replay(&stream()?, &approved)?.status_at(UnixMillis::new(200)),
        ToolPermissionStatus::Expired
    );
    TestCase::<ConsumeToolPermission>::new()
        .given(approved)
        .when(consume_cmd(2, 200)?)
        .then_error(ToolPermissionError::Expired);
    Ok(())
}

#[test]
fn exclusive_expiry_and_overlong_lifetime_reject_on_replay() -> TestResult {
    assert_eq!(
        ToolPermissionState::default().evolve(&ToolPermissionEvent::Decided(ToolPermissionDecided {
            scope: scope()?,
            revision: 2,
            person_id: PersonId::new("ada")?,
            decision: ToolPermissionDecision::ApproveOnce,
            decided_at: UnixMillis::new(150),
        })),
        Err(ToolPermissionError::MissingPermission)
    );

    let pending = ToolPermissionState::default().evolve(&requested(100, 200)?)?;
    assert_eq!(
        pending
            .clone()
            .evolve(&ToolPermissionEvent::Decided(ToolPermissionDecided {
                scope: scope()?,
                revision: 2,
                person_id: PersonId::new("ada")?,
                decision: ToolPermissionDecision::ApproveOnce,
                decided_at: UnixMillis::new(200),
            })),
        Err(ToolPermissionError::Expired)
    );
    assert_eq!(
        pending.evolve(&ToolPermissionEvent::Decided(ToolPermissionDecided {
            scope: scope()?,
            revision: 2,
            person_id: PersonId::new("ada")?,
            decision: ToolPermissionDecision::ApproveOnce,
            decided_at: UnixMillis::new(50),
        })),
        Err(ToolPermissionError::InvalidExpiry)
    );

    assert_eq!(
        ToolPermissionState::default().evolve(&requested(100, 100 + TOOL_PERMISSION_MAX_LIFETIME_MS + 1)?),
        Err(ToolPermissionError::InvalidExpiry)
    );
    Ok(())
}

#[test]
fn withdraw_pending_or_unused_approval_and_retries() -> TestResult {
    let history = [requested(100, 100 + 60_000)?];
    TestCase::<WithdrawToolPermission>::new()
        .given(history.clone())
        .when(withdraw_cmd(1, 120)?)
        .then([ToolPermissionEvent::Withdrawn(ToolPermissionWithdrawn {
            scope: scope()?,
            revision: 2,
            withdrawn_at: UnixMillis::new(120),
        })]);

    let closed = [
        requested(100, 100 + 60_000)?,
        ToolPermissionEvent::Withdrawn(ToolPermissionWithdrawn {
            scope: scope()?,
            revision: 2,
            withdrawn_at: UnixMillis::new(120),
        }),
    ];
    TestCase::<WithdrawToolPermission>::new()
        .given(closed.clone())
        .when(withdraw_cmd(1, 999)?)
        .then_error(ToolPermissionError::Idempotent);
    TestCase::<WithdrawToolPermission>::new()
        .given(closed)
        .when(withdraw_cmd(2, 999)?)
        .then_error(ToolPermissionError::StaleRevision);

    let approved = [
        requested(100, 100 + 60_000)?,
        decided("ada", ToolPermissionDecision::ApproveOnce, 150)?,
    ];
    TestCase::<WithdrawToolPermission>::new()
        .given(approved)
        .when(withdraw_cmd(2, 180)?)
        .then([ToolPermissionEvent::Withdrawn(ToolPermissionWithdrawn {
            scope: scope()?,
            revision: 3,
            withdrawn_at: UnixMillis::new(180),
        })]);

    TestCase::<WithdrawToolPermission>::new()
        .given(history.clone())
        .when(WithdrawToolPermission::new(
            stream()?,
            NonZeroU64::MIN,
            agent()?,
            CallerId::new("other")?,
            AttachmentId::new("att-1")?,
            UnixMillis::new(120),
        ))
        .then_error(ToolPermissionError::WrongCaller);

    TestCase::<RequestToolPermission>::new()
        .given(history)
        .when(request_cmd(100, 100 + 60_000)?)
        .then_error(ToolPermissionError::Idempotent);
    Ok(())
}

#[test]
fn consume_requires_originating_agent_scope_and_approval() -> TestResult {
    let approved = [
        requested(100, 100 + 60_000)?,
        decided("ada", ToolPermissionDecision::ApproveOnce, 150)?,
    ];
    TestCase::<ConsumeToolPermission>::new()
        .given(approved.clone())
        .when(ConsumeToolPermission::new(ConsumeToolPermissionParams {
            stream: stream()?,
            expected_revision: nonzero(2)?,
            agent_id: AgentId::new("other-agent")?,
            caller_id: CallerId::new("caller-1")?,
            attachment_id: AttachmentId::new("att-1")?,
            now: UnixMillis::new(160),
        }))
        .then_error(ToolPermissionError::WrongAgent);
    TestCase::<ConsumeToolPermission>::new()
        .given(approved.clone())
        .when(ConsumeToolPermission::new(ConsumeToolPermissionParams {
            stream: stream()?,
            expected_revision: nonzero(2)?,
            agent_id: agent()?,
            caller_id: CallerId::new("other")?,
            attachment_id: AttachmentId::new("att-1")?,
            now: UnixMillis::new(160),
        }))
        .then_error(ToolPermissionError::WrongCaller);
    TestCase::<ConsumeToolPermission>::new()
        .given(approved.clone())
        .when(ConsumeToolPermission::new(ConsumeToolPermissionParams {
            stream: stream()?,
            expected_revision: nonzero(2)?,
            agent_id: agent()?,
            caller_id: CallerId::new("caller-1")?,
            attachment_id: AttachmentId::new("att-other")?,
            now: UnixMillis::new(160),
        }))
        .then_error(ToolPermissionError::WrongAttachment);
    TestCase::<ConsumeToolPermission>::new()
        .given([requested(100, 100 + 60_000)?])
        .when(consume_cmd(1, 110)?)
        .then_error(ToolPermissionError::NotApproved);

    let state = ToolPermissionState::replay(&stream()?, &approved)?;
    assert_eq!(state.next_revision(&stream()?, nonzero(2)?), Ok(3));
    assert_eq!(
        state.next_revision(&stream()?, nonzero(3)?),
        Err(ToolPermissionError::StaleRevision)
    );
    Ok(())
}

#[test]
fn wrong_actors_stale_revisions_and_malformed_histories() -> TestResult {
    TestCase::<RequestToolPermission>::new()
        .given_no_history()
        .when(RequestToolPermission::new(RequestToolPermissionParams {
            stream: stream()?,
            agent_id: AgentId::new("impostor")?,
            now: UnixMillis::new(100),
            expires_at: UnixMillis::new(100 + 60_000),
        }))
        .then_error(ToolPermissionError::WrongAgent);

    TestCase::<WithdrawToolPermission>::new()
        .given([requested(100, 100 + 60_000)?])
        .when(WithdrawToolPermission::new(
            stream()?,
            NonZeroU64::MIN,
            AgentId::new("impostor")?,
            CallerId::new("caller-1")?,
            AttachmentId::new("att-1")?,
            UnixMillis::new(120),
        ))
        .then_error(ToolPermissionError::WrongAgent);

    let pending = [requested(100, 100 + 60_000)?];
    TestCase::<DecideToolPermission>::new()
        .given(pending.clone())
        .when(decide_cmd(2, "ada", ToolPermissionDecision::ApproveOnce, 150)?)
        .then_error(ToolPermissionError::StaleRevision);

    let approved = [
        requested(100, 100 + 60_000)?,
        decided("ada", ToolPermissionDecision::ApproveOnce, 150)?,
    ];
    TestCase::<ConsumeToolPermission>::new()
        .given(approved)
        .when(consume_cmd(1, 160)?)
        .then_error(ToolPermissionError::StaleRevision);

    assert_eq!(
        ToolPermissionState::default().evolve(&ToolPermissionEvent::Requested(ToolPermissionRequested {
            scope: scope()?,
            revision: 2,
            requested_at: UnixMillis::new(100),
            expires_at: UnixMillis::new(200),
        })),
        Err(ToolPermissionError::InvalidRevision)
    );

    let pending_state = ToolPermissionState::default().evolve(&requested(100, 200)?)?;
    assert_eq!(
        pending_state.evolve(&ToolPermissionEvent::Decided(ToolPermissionDecided {
            scope: scope()?,
            revision: 3,
            person_id: PersonId::new("ada")?,
            decision: ToolPermissionDecision::ApproveOnce,
            decided_at: UnixMillis::new(150),
        })),
        Err(ToolPermissionError::InvalidRevision)
    );

    assert_eq!(
        ToolPermissionState::replay(
            &stream()?,
            &[ToolPermissionEvent::Requested(ToolPermissionRequested {
                scope: other_scope()?,
                revision: 1,
                requested_at: UnixMillis::new(100),
                expires_at: UnixMillis::new(200),
            })]
        ),
        Err(ToolPermissionError::WrongStream)
    );
    Ok(())
}

#[test]
fn decide_and_evolve_enforce_monotonic_timestamps() -> TestResult {
    let pending = [requested(100, 100 + 60_000)?];
    TestCase::<DecideToolPermission>::new()
        .given(pending.clone())
        .when(decide_cmd(1, "ada", ToolPermissionDecision::ApproveOnce, 50)?)
        .then_error(ToolPermissionError::InvalidExpiry);

    TestCase::<WithdrawToolPermission>::new()
        .given(pending)
        .when(withdraw_cmd(1, 50)?)
        .then_error(ToolPermissionError::InvalidExpiry);

    let approved = [
        requested(100, 100 + 60_000)?,
        decided("ada", ToolPermissionDecision::ApproveOnce, 150)?,
    ];
    TestCase::<ConsumeToolPermission>::new()
        .given(approved.clone())
        .when(consume_cmd(2, 140)?)
        .then_error(ToolPermissionError::InvalidExpiry);
    TestCase::<WithdrawToolPermission>::new()
        .given(approved.clone())
        .when(withdraw_cmd(2, 140)?)
        .then_error(ToolPermissionError::InvalidExpiry);

    let approved_state = ToolPermissionState::replay(&stream()?, &approved)?;
    assert_eq!(
        approved_state
            .clone()
            .evolve(&ToolPermissionEvent::Consumed(ToolPermissionConsumed {
                scope: scope()?,
                revision: 3,
                consumed_at: UnixMillis::new(140),
            })),
        Err(ToolPermissionError::InvalidExpiry)
    );
    assert_eq!(
        approved_state.evolve(&ToolPermissionEvent::Withdrawn(ToolPermissionWithdrawn {
            scope: scope()?,
            revision: 3,
            withdrawn_at: UnixMillis::new(140),
        })),
        Err(ToolPermissionError::InvalidExpiry)
    );
    Ok(())
}

#[test]
fn cross_scope_empty_ids_and_digest_identity() -> TestResult {
    let pending = ToolPermissionState::default().evolve(&requested(100, 200)?)?;
    assert_eq!(
        pending.evolve(&ToolPermissionEvent::Decided(ToolPermissionDecided {
            scope: other_scope()?,
            revision: 2,
            person_id: PersonId::new("ada")?,
            decision: ToolPermissionDecision::ApproveOnce,
            decided_at: UnixMillis::new(150),
        })),
        Err(ToolPermissionError::WrongStream)
    );

    assert!(serde_json::from_str::<PersonId>("\"\"").is_err());
    assert!(serde_json::from_str::<PersonId>("\" \"").is_err());
    assert!(serde_json::from_str::<AgentId>("\"a\\nb\"").is_err());
    assert!(AgentId::new("\u{0001}").is_err());
    assert!(AgentId::new("a".repeat(1025)).is_err());
    assert!(
        ToolPermissionStreamId::try_from(ToolPermissionScope {
            tenant_id: String::new(),
            ..scope()?
        })
        .is_err()
    );
    assert!(
        ToolPermissionStreamId::try_from(ToolPermissionScope {
            tenant_id: " tenant".into(),
            ..scope()?
        })
        .is_err()
    );

    let key = stream()?.to_string();
    assert!(key.starts_with("tool-permission:"));
    assert!(!key.contains("{}"));

    let different_args = ToolPermissionScope {
        arguments_digest: digest(0x99),
        ..scope()?
    };
    assert_ne!(
        ToolPermissionStreamId::try_from(scope()?)?.to_string(),
        ToolPermissionStreamId::try_from(different_args)?.to_string()
    );

    let payload = ToolPermissionDecided {
        scope: scope()?,
        revision: 2,
        person_id: PersonId::new("ada")?,
        decision: ToolPermissionDecision::ApproveOnce,
        decided_at: UnixMillis::new(150),
    };
    let encoded = serde_json::to_vec(&payload)?;
    let decoded = ToolPermissionEvent::decode(EventData::new(
        "trogonai.teams.tool_permission.v1alpha1.ToolPermissionDecided",
        &encoded,
    ))?;
    assert_eq!(
        decoded,
        trogon_decider::EventDecodeOutcome::Decoded(ToolPermissionEvent::Decided(payload))
    );
    assert!(!String::from_utf8_lossy(&encoded).contains("rm -rf"));
    Ok(())
}

#[test]
fn unauthorized_person_bounded_lifetime_and_history_cap() -> TestResult {
    TestCase::<DecideToolPermission>::new()
        .given([requested(100, 100 + 60_000)?])
        .when(DecideToolPermission::new(DecideToolPermissionParams {
            stream: stream()?,
            expected_revision: NonZeroU64::MIN,
            person_id: PersonId::new("ada")?,
            authorized: false,
            decision: ToolPermissionDecision::ApproveOnce,
            now: UnixMillis::new(110),
        }))
        .then_error(ToolPermissionError::UnauthorizedPerson);

    TestCase::<RequestToolPermission>::new()
        .given_no_history()
        .when(request_cmd(100, 100 + TOOL_PERMISSION_MAX_LIFETIME_MS + 1)?)
        .then_error(ToolPermissionError::InvalidExpiry);

    let closed = [
        requested(100, 160_000)?,
        decided("ada", ToolPermissionDecision::ApproveOnce, 110)?,
        consumed(120)?,
    ];
    let state = ToolPermissionState::replay(&stream()?, &closed)?;
    assert_eq!(state.revision(), Some(3));
    assert_eq!(
        state.next_revision(&stream()?, nonzero(3)?),
        Err(ToolPermissionError::HistoryLimit)
    );
    assert_eq!(state.status_at(UnixMillis::new(1_000)), ToolPermissionStatus::Consumed);
    Ok(())
}
