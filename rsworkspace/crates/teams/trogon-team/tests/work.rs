#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::num::NonZeroU64;

use trogon_decider::testing::assert_round_trips;
use trogon_decider::{Decider, Evolve, TestCase, WritePrecondition};
use trogon_team::{
    Budget, CallerId, CancelWork, CapabilityId, ClaimWork, ClaimWorkParams, CompleteWork, CompleteWorkParams,
    CorrelationId, EvidenceRef, FencingToken, OfferId, OfferWork, RenewWork, ResultId, RoleId, TaskId, UnixMillis,
    WORK_HISTORY_LIMIT, WorkCancelled, WorkClaimed, WorkCompleted, WorkError, WorkEvent, WorkOffered, WorkPhase,
    WorkRenewed, WorkScope, WorkSnapshot, WorkState, WorkStreamId,
};

fn stream() -> WorkStreamId {
    WorkStreamId::try_from(WorkScope::new("tenant", "shop", "checkout", TaskId::new("verify-retry").unwrap()).unwrap())
        .unwrap()
}

fn offer_cmd() -> OfferWork {
    OfferWork::new(
        stream(),
        OfferId::new("offer-1").unwrap(),
        RoleId::new("tester").unwrap(),
        CorrelationId::new("corr-1").unwrap(),
        EvidenceRef::new("ev-1").unwrap(),
        vec![CapabilityId::new("payments.test").unwrap()],
        Budget::new(10),
    )
}

fn offered() -> WorkEvent {
    WorkEvent::Offered(WorkOffered {
        scope: stream().scope().clone(),
        revision: 1,
        offer_id: OfferId::new("offer-1").unwrap(),
        role: RoleId::new("tester").unwrap(),
        correlation: CorrelationId::new("corr-1").unwrap(),
        evidence: EvidenceRef::new("ev-1").unwrap(),
        required_capabilities: vec![CapabilityId::new("payments.test").unwrap()],
        budget: Budget::new(10),
    })
}

fn claim_cmd(revision: u64, caller: &str, now: u64, expires: u64) -> ClaimWork {
    ClaimWork::new(ClaimWorkParams {
        stream: stream(),
        expected_revision: NonZeroU64::new(revision).unwrap(),
        caller: CallerId::new(caller).unwrap(),
        role: RoleId::new("tester").unwrap(),
        live_roles: [RoleId::new("tester").unwrap()].into(),
        capabilities: [CapabilityId::new("payments.test").unwrap()].into(),
        capacity: Budget::new(20),
        budget: Budget::new(5),
        now: UnixMillis::new(now),
        expires_at: UnixMillis::new(expires),
    })
}

fn claimed(revision: u64, fence: u64, caller: &str, expires: u64) -> WorkEvent {
    WorkEvent::Claimed(WorkClaimed {
        scope: stream().scope().clone(),
        revision,
        fencing_token: FencingToken::new(fence).unwrap(),
        caller: CallerId::new(caller).unwrap(),
        role: RoleId::new("tester").unwrap(),
        capabilities: vec![CapabilityId::new("payments.test").unwrap()],
        budget: Budget::new(5),
        expires_at: UnixMillis::new(expires),
    })
}

#[test]
fn offer_claim_complete_round_trips_and_rejects_late_results() {
    assert_eq!(OfferWork::WRITE_PRECONDITION, WritePrecondition::StreamUnchanged);
    assert_eq!(ClaimWork::WRITE_PRECONDITION, WritePrecondition::StreamUnchanged);
    TestCase::<OfferWork>::new()
        .given_no_history()
        .when(offer_cmd())
        .then([offered()]);

    let after_offer = [offered()];
    TestCase::<ClaimWork>::new()
        .given(after_offer.clone())
        .when(claim_cmd(1, "kit", 100, 200))
        .then([claimed(2, 1, "kit", 200)]);

    let history = [offered(), claimed(2, 1, "kit", 200)];
    let complete = CompleteWork::new(CompleteWorkParams {
        stream: stream(),
        expected_revision: NonZeroU64::new(2).unwrap(),
        fencing_token: FencingToken::INITIAL,
        caller: CallerId::new("kit").unwrap(),
        result_id: ResultId::new("result-1").unwrap(),
        correlation: CorrelationId::new("corr-result").unwrap(),
        evidence: EvidenceRef::new("ev-result").unwrap(),
        now: UnixMillis::new(150),
    });
    TestCase::<CompleteWork>::new()
        .given(history.clone())
        .when(complete)
        .then([WorkEvent::Completed(WorkCompleted {
            scope: stream().scope().clone(),
            revision: 3,
            fencing_token: FencingToken::INITIAL,
            caller: CallerId::new("kit").unwrap(),
            result_id: ResultId::new("result-1").unwrap(),
            correlation: CorrelationId::new("corr-result").unwrap(),
            evidence: EvidenceRef::new("ev-result").unwrap(),
        })]);

    let reassigned = [offered(), claimed(2, 1, "kit", 200), claimed(3, 2, "sol", 400)];
    TestCase::<CompleteWork>::new()
        .given(reassigned)
        .when(CompleteWork::new(CompleteWorkParams {
            stream: stream(),
            expected_revision: NonZeroU64::new(3).unwrap(),
            fencing_token: FencingToken::INITIAL,
            caller: CallerId::new("kit").unwrap(),
            result_id: ResultId::new("late").unwrap(),
            correlation: CorrelationId::new("corr-late").unwrap(),
            evidence: EvidenceRef::new("ev-late").unwrap(),
            now: UnixMillis::new(350),
        }))
        .then_error(WorkError::StaleFence);

    for event in &history {
        assert_round_trips(event.clone());
    }
}

#[test]
fn expiry_reassigns_with_a_monotone_fence_and_idempotent_offer() {
    let history = [offered(), claimed(2, 1, "kit", 200)];
    TestCase::<ClaimWork>::new()
        .given(history.clone())
        .when(claim_cmd(2, "sol", 150, 300))
        .then_error(WorkError::ClaimHeld);
    TestCase::<ClaimWork>::new()
        .given(history)
        .when(claim_cmd(2, "sol", 250, 400))
        .then([claimed(3, 2, "sol", 400)]);

    TestCase::<OfferWork>::new()
        .given([offered()])
        .when(offer_cmd())
        .then_error(WorkError::Idempotent);
    TestCase::<OfferWork>::new()
        .given([offered()])
        .when(OfferWork::new(
            stream(),
            OfferId::new("offer-1").unwrap(),
            RoleId::new("tester").unwrap(),
            CorrelationId::new("other").unwrap(),
            EvidenceRef::new("ev-1").unwrap(),
            vec![CapabilityId::new("payments.test").unwrap()],
            Budget::new(10),
        ))
        .then_error(WorkError::Conflict);
}

#[test]
fn renew_cancel_and_authorization_guards() {
    let history = [offered(), claimed(2, 1, "kit", 200)];
    TestCase::<RenewWork>::new()
        .given(history.clone())
        .when(RenewWork::new(
            stream(),
            NonZeroU64::new(2).unwrap(),
            FencingToken::INITIAL,
            CallerId::new("kit").unwrap(),
            UnixMillis::new(150),
            UnixMillis::new(300),
        ))
        .then([WorkEvent::Renewed(WorkRenewed {
            scope: stream().scope().clone(),
            revision: 3,
            fencing_token: FencingToken::INITIAL,
            caller: CallerId::new("kit").unwrap(),
            expires_at: UnixMillis::new(300),
        })]);

    TestCase::<ClaimWork>::new()
        .given([offered()])
        .when(ClaimWork::new(ClaimWorkParams {
            stream: stream(),
            expected_revision: NonZeroU64::MIN,
            caller: CallerId::new("kit").unwrap(),
            role: RoleId::new("tester").unwrap(),
            live_roles: [RoleId::new("reviewer").unwrap()].into(),
            capabilities: [CapabilityId::new("payments.test").unwrap()].into(),
            capacity: Budget::new(20),
            budget: Budget::new(5),
            now: UnixMillis::new(100),
            expires_at: UnixMillis::new(200),
        }))
        .then_error(WorkError::WrongRole);

    TestCase::<ClaimWork>::new()
        .given([offered()])
        .when(ClaimWork::new(ClaimWorkParams {
            stream: stream(),
            expected_revision: NonZeroU64::MIN,
            caller: CallerId::new("kit").unwrap(),
            role: RoleId::new("tester").unwrap(),
            live_roles: [RoleId::new("tester").unwrap()].into(),
            capabilities: [].into(),
            capacity: Budget::new(20),
            budget: Budget::new(5),
            now: UnixMillis::new(100),
            expires_at: UnixMillis::new(200),
        }))
        .then_error(WorkError::MissingCapability);

    TestCase::<ClaimWork>::new()
        .given([offered()])
        .when(ClaimWork::new(ClaimWorkParams {
            stream: stream(),
            expected_revision: NonZeroU64::MIN,
            caller: CallerId::new("kit").unwrap(),
            role: RoleId::new("tester").unwrap(),
            live_roles: [RoleId::new("tester").unwrap()].into(),
            capabilities: [CapabilityId::new("payments.test").unwrap()].into(),
            capacity: Budget::new(4),
            budget: Budget::new(5),
            now: UnixMillis::new(100),
            expires_at: UnixMillis::new(200),
        }))
        .then_error(WorkError::BudgetExceeded);

    TestCase::<CancelWork>::new()
        .given([offered()])
        .when(CancelWork::offered(stream(), NonZeroU64::MIN, UnixMillis::new(1)))
        .then([WorkEvent::Cancelled(WorkCancelled {
            scope: stream().scope().clone(),
            revision: 2,
            fencing_token: None,
            caller: None,
        })]);

    TestCase::<CancelWork>::new()
        .given(history)
        .when(CancelWork::claimed(
            stream(),
            NonZeroU64::new(2).unwrap(),
            FencingToken::INITIAL,
            CallerId::new("sol").unwrap(),
            UnixMillis::new(150),
        ))
        .then_error(WorkError::WrongCaller);

    let state = WorkState::replay(&stream(), &[offered(), claimed(2, 1, "kit", 200)]).unwrap();
    assert!(matches!(
        state.phase(),
        WorkPhase::Claimed {
            fencing_token,
            caller,
            ..
        } if *fencing_token == FencingToken::INITIAL && caller.as_str() == "kit"
    ));
}

#[test]
fn untrusted_history_changed_retries_limits_and_stale_lease_are_rejected() {
    let foreign = WorkScope::new("elsewhere", "shop", "checkout", TaskId::new("verify-retry").unwrap()).unwrap();
    let foreign_offer = WorkEvent::Offered(WorkOffered {
        scope: foreign.clone(),
        revision: 1,
        offer_id: OfferId::new("offer-1").unwrap(),
        role: RoleId::new("tester").unwrap(),
        correlation: CorrelationId::new("corr-1").unwrap(),
        evidence: EvidenceRef::new("ev-1").unwrap(),
        required_capabilities: vec![CapabilityId::new("payments.test").unwrap()],
        budget: Budget::new(10),
    });
    assert_eq!(
        WorkState::replay(&stream(), std::slice::from_ref(&foreign_offer)),
        Err(WorkError::WrongStream)
    );
    TestCase::<ClaimWork>::new()
        .given([foreign_offer])
        .when(claim_cmd(1, "kit", 100, 200))
        .then_error(WorkError::WrongStream);

    let mixed = [
        offered(),
        WorkEvent::Claimed(WorkClaimed {
            scope: foreign,
            revision: 2,
            fencing_token: FencingToken::INITIAL,
            caller: CallerId::new("kit").unwrap(),
            role: RoleId::new("tester").unwrap(),
            capabilities: vec![CapabilityId::new("payments.test").unwrap()],
            budget: Budget::new(5),
            expires_at: UnixMillis::new(200),
        }),
    ];
    assert_eq!(WorkState::replay(&stream(), &mixed), Err(WorkError::WrongStream));

    let history = [offered(), claimed(2, 1, "kit", 200)];
    let completed = [
        offered(),
        claimed(2, 1, "kit", 200),
        WorkEvent::Completed(WorkCompleted {
            scope: stream().scope().clone(),
            revision: 3,
            fencing_token: FencingToken::INITIAL,
            caller: CallerId::new("kit").unwrap(),
            result_id: ResultId::new("result-1").unwrap(),
            correlation: CorrelationId::new("corr-result").unwrap(),
            evidence: EvidenceRef::new("ev-result").unwrap(),
        }),
    ];
    TestCase::<OfferWork>::new()
        .given(completed.clone())
        .when(offer_cmd())
        .then_error(WorkError::Idempotent);
    TestCase::<OfferWork>::new()
        .given(completed.clone())
        .when(OfferWork::new(
            stream(),
            OfferId::new("offer-1").unwrap(),
            RoleId::new("tester").unwrap(),
            CorrelationId::new("corr-1").unwrap(),
            EvidenceRef::new("ev-1").unwrap(),
            vec![CapabilityId::new("payments.test").unwrap()],
            Budget::new(12),
        ))
        .then_error(WorkError::Conflict);
    TestCase::<CompleteWork>::new()
        .given(completed.clone())
        .when(CompleteWork::new(CompleteWorkParams {
            stream: stream(),
            expected_revision: NonZeroU64::new(3).unwrap(),
            fencing_token: FencingToken::INITIAL,
            caller: CallerId::new("kit").unwrap(),
            result_id: ResultId::new("result-1").unwrap(),
            correlation: CorrelationId::new("corr-result").unwrap(),
            evidence: EvidenceRef::new("ev-result").unwrap(),
            now: UnixMillis::new(150),
        }))
        .then_error(WorkError::Idempotent);
    TestCase::<CompleteWork>::new()
        .given(completed)
        .when(CompleteWork::new(CompleteWorkParams {
            stream: stream(),
            expected_revision: NonZeroU64::new(3).unwrap(),
            fencing_token: FencingToken::INITIAL,
            caller: CallerId::new("kit").unwrap(),
            result_id: ResultId::new("changed").unwrap(),
            correlation: CorrelationId::new("corr-result").unwrap(),
            evidence: EvidenceRef::new("ev-result").unwrap(),
            now: UnixMillis::new(150),
        }))
        .then_error(WorkError::Conflict);

    TestCase::<CompleteWork>::new()
        .given(history)
        .when(CompleteWork::new(CompleteWorkParams {
            stream: stream(),
            expected_revision: NonZeroU64::new(2).unwrap(),
            fencing_token: FencingToken::INITIAL,
            caller: CallerId::new("kit").unwrap(),
            result_id: ResultId::new("late").unwrap(),
            correlation: CorrelationId::new("corr-late").unwrap(),
            evidence: EvidenceRef::new("ev-late").unwrap(),
            now: UnixMillis::new(200),
        }))
        .then_error(WorkError::ClaimExpired);

    let claimed_at_limit = WorkState::from_snapshot(WorkSnapshot {
        scope: Some(stream().scope().clone()),
        revision: Some(WORK_HISTORY_LIMIT.get()),
        phase: WorkPhase::Claimed {
            offer_id: OfferId::new("offer-1").unwrap(),
            role: RoleId::new("tester").unwrap(),
            correlation: CorrelationId::new("corr-1").unwrap(),
            evidence: EvidenceRef::new("ev-1").unwrap(),
            required_capabilities: vec![CapabilityId::new("payments.test").unwrap()],
            offer_budget: Budget::new(10),
            fencing_token: FencingToken::INITIAL,
            caller: CallerId::new("kit").unwrap(),
            capabilities: vec![CapabilityId::new("payments.test").unwrap()],
            budget: Budget::new(5),
            expires_at: UnixMillis::new(200),
        },
    });
    assert_eq!(
        claimed_at_limit.evolve(&WorkEvent::Renewed(WorkRenewed {
            scope: stream().scope().clone(),
            revision: WORK_HISTORY_LIMIT.get() + 1,
            fencing_token: FencingToken::INITIAL,
            caller: CallerId::new("kit").unwrap(),
            expires_at: UnixMillis::new(300),
        })),
        Err(WorkError::HistoryLimit)
    );
}
