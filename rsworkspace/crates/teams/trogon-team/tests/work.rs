#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::num::NonZeroU64;

use trogon_decider::testing::assert_round_trips;
use trogon_decider::{Decider, EventData, EventDecode, EventType, Evolve, TestCase, WritePrecondition};
use trogon_team::{
    Budget, CallerId, CancelWork, CapabilityId, ClaimWork, ClaimWorkParams, CompleteWork, CompleteWorkParams,
    CorrelationId, EvidenceRef, FencingToken, OfferId, OfferWork, PRIVATE_WORK_ATTEMPT_LIMIT, PrivateRecipient,
    PrivateWorkFailure, RenewWork, ResultId, RoleId, TaskId, UnixMillis, WORK_HISTORY_LIMIT, WorkCancelled,
    WorkClaimed, WorkCompleted, WorkError, WorkEvent, WorkOffered, WorkPhase, WorkPrivateOffered, WorkRenewed,
    WorkScope, WorkSnapshot, WorkState, WorkStreamId,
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

fn completed(revision: u64, fence: u64, caller: &str) -> WorkEvent {
    WorkEvent::Completed(WorkCompleted {
        scope: stream().scope().clone(),
        revision,
        fencing_token: FencingToken::new(fence).unwrap(),
        caller: CallerId::new(caller).unwrap(),
        result_id: ResultId::new("result-1").unwrap(),
        correlation: CorrelationId::new("corr-result").unwrap(),
        evidence: EvidenceRef::new("ev-result").unwrap(),
    })
}

#[test]
fn completed_retains_claim_budget_below_offer() {
    let history = [offered(), claimed(2, 1, "kit", 200), completed(3, 1, "kit")];
    let state = WorkState::replay(&stream(), &history).unwrap();
    assert!(matches!(
        state.phase(),
        WorkPhase::Completed {
            offer_budget,
            claim_budget: Some(claim_budget),
            ..
        } if *offer_budget == Budget::new(10) && *claim_budget == Budget::new(5)
    ));
    let mut legacy = serde_json::to_value(state.snapshot()).unwrap();
    legacy["phase"].as_object_mut().unwrap().remove("claim_budget");
    let snapshot: WorkSnapshot = serde_json::from_value(legacy).unwrap();
    assert!(matches!(
        snapshot.phase,
        WorkPhase::Completed { claim_budget: None, .. }
    ));
}

#[test]
fn completed_retains_replacement_claim_budget_after_expiry() {
    let mut replacement = claimed(3, 2, "sol", 400);
    let WorkEvent::Claimed(ref mut claim) = replacement else {
        unreachable!()
    };
    claim.budget = Budget::new(3);
    let history = [
        offered(),
        claimed(2, 1, "kit", 200),
        replacement,
        completed(4, 2, "sol"),
    ];
    let state = WorkState::replay(&stream(), &history).unwrap();
    assert!(matches!(
        state.phase(),
        WorkPhase::Completed {
            offer_budget,
            claim_budget: Some(claim_budget),
            caller,
            fencing_token,
            ..
        } if *offer_budget == Budget::new(10)
            && *claim_budget == Budget::new(3)
            && caller.as_str() == "sol"
            && fencing_token.get() == 2
    ));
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
            failure: None,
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
        private_recipient: None,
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

const PEER_ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn recipient(caller: &str) -> PrivateRecipient {
    PrivateRecipient::new(CallerId::new(caller).unwrap(), PEER_ID.to_string(), 3).unwrap()
}

fn private_offer_cmd(caller: &str) -> OfferWork {
    offer_cmd().with_private_recipient(recipient(caller))
}

fn private_offered(caller: &str) -> WorkEvent {
    WorkEvent::PrivateOffered(WorkPrivateOffered {
        offered: WorkOffered {
            scope: stream().scope().clone(),
            revision: 1,
            offer_id: OfferId::new("offer-1").unwrap(),
            role: RoleId::new("tester").unwrap(),
            correlation: CorrelationId::new("corr-1").unwrap(),
            evidence: EvidenceRef::new("ev-1").unwrap(),
            required_capabilities: vec![CapabilityId::new("payments.test").unwrap()],
            budget: Budget::new(10),
        },
        recipient: recipient(caller),
    })
}

#[test]
fn private_recipient_rejects_non_canonical_peer_ids_and_zero_revisions() {
    let caller = CallerId::new("kit").unwrap();
    assert_eq!(
        PrivateRecipient::new(caller.clone(), "not-a-peer".into(), 1),
        Err(WorkError::InvalidId)
    );
    assert_eq!(
        PrivateRecipient::new(caller.clone(), PEER_ID.to_ascii_uppercase(), 1),
        Err(WorkError::InvalidId)
    );
    assert_eq!(
        PrivateRecipient::new(caller, PEER_ID.into(), 0),
        Err(WorkError::InvalidRevision)
    );
}

#[test]
fn private_offer_binds_the_recipient_through_claim_complete_and_codec() {
    TestCase::<OfferWork>::new()
        .given_no_history()
        .when(private_offer_cmd("kit"))
        .then([private_offered("kit")]);

    let after_offer = [private_offered("kit")];
    TestCase::<ClaimWork>::new()
        .given(after_offer.clone())
        .when(claim_cmd(1, "kit", 100, 200).with_private_recipient(recipient("kit")))
        .then([claimed(2, 1, "kit", 200)]);

    TestCase::<ClaimWork>::new()
        .given(after_offer.clone())
        .when(claim_cmd(1, "kit", 100, 200))
        .then_error(WorkError::WrongCaller);
    TestCase::<ClaimWork>::new()
        .given(after_offer.clone())
        .when(claim_cmd(1, "sol", 100, 200).with_private_recipient(recipient("kit")))
        .then_error(WorkError::WrongCaller);
    TestCase::<ClaimWork>::new()
        .given(after_offer)
        .when(claim_cmd(1, "sol", 100, 200).with_private_recipient(recipient("sol")))
        .then_error(WorkError::WrongCaller);

    let history = [private_offered("kit"), claimed(2, 1, "kit", 200)];
    let state = WorkState::replay(&stream(), &history).unwrap();
    assert_eq!(state.private_recipient(), Some(&recipient("kit")));
    assert!(matches!(state.phase(), WorkPhase::Claimed { .. }));

    TestCase::<CompleteWork>::new()
        .given(history.clone())
        .when(CompleteWork::new(CompleteWorkParams {
            stream: stream(),
            expected_revision: NonZeroU64::new(2).unwrap(),
            fencing_token: FencingToken::INITIAL,
            caller: CallerId::new("kit").unwrap(),
            result_id: ResultId::new("result-1").unwrap(),
            correlation: CorrelationId::new("corr-result").unwrap(),
            evidence: EvidenceRef::new("ev-result").unwrap(),
            now: UnixMillis::new(150),
        }))
        .then([WorkEvent::Completed(WorkCompleted {
            scope: stream().scope().clone(),
            revision: 3,
            fencing_token: FencingToken::INITIAL,
            caller: CallerId::new("kit").unwrap(),
            result_id: ResultId::new("result-1").unwrap(),
            correlation: CorrelationId::new("corr-result").unwrap(),
            evidence: EvidenceRef::new("ev-result").unwrap(),
        })]);

    let completed = WorkState::replay(
        &stream(),
        &[
            private_offered("kit"),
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
        ],
    )
    .unwrap();
    assert_eq!(completed.private_recipient(), Some(&recipient("kit")));

    assert_eq!(
        private_offered("kit").event_type().unwrap(),
        "trogonai.teams.work.v1alpha1.WorkPrivateOffered"
    );
    assert_ne!(
        offered().event_type().unwrap(),
        private_offered("kit").event_type().unwrap()
    );
    assert_round_trips(private_offered("kit"));
}

#[test]
fn private_binding_is_idempotent_and_rejects_mismatched_offer_retries() {
    TestCase::<OfferWork>::new()
        .given([private_offered("kit")])
        .when(private_offer_cmd("kit"))
        .then_error(WorkError::Idempotent);
    TestCase::<OfferWork>::new()
        .given([private_offered("kit")])
        .when(offer_cmd())
        .then_error(WorkError::Conflict);
    TestCase::<OfferWork>::new()
        .given([offered()])
        .when(private_offer_cmd("kit"))
        .then_error(WorkError::Conflict);
    TestCase::<OfferWork>::new()
        .given([private_offered("kit")])
        .when(private_offer_cmd("sol"))
        .then_error(WorkError::Conflict);
}

#[test]
fn unbound_offers_stay_claimable_for_ordinary_and_private_claims() {
    TestCase::<ClaimWork>::new()
        .given([offered()])
        .when(claim_cmd(1, "kit", 100, 200))
        .then([claimed(2, 1, "kit", 200)]);
    TestCase::<ClaimWork>::new()
        .given([offered()])
        .when(claim_cmd(1, "kit", 100, 200).with_private_recipient(recipient("kit")))
        .then([claimed(2, 1, "kit", 200)]);
}

#[test]
fn private_claims_require_the_bound_recipient_even_after_expiry() {
    let history = [private_offered("kit"), claimed(2, 1, "kit", 200)];
    TestCase::<ClaimWork>::new()
        .given(history.clone())
        .when(claim_cmd(2, "kit", 250, 400).with_private_recipient(recipient("kit")))
        .then([claimed(3, 2, "kit", 400)]);
    TestCase::<ClaimWork>::new()
        .given(history.clone())
        .when(claim_cmd(2, "sol", 250, 400))
        .then_error(WorkError::WrongCaller);
    TestCase::<ClaimWork>::new()
        .given(history)
        .when(claim_cmd(2, "sol", 250, 400).with_private_recipient(recipient("sol")))
        .then_error(WorkError::WrongCaller);
}

#[test]
fn claim_replay_rejects_callers_that_do_not_match_the_private_recipient() {
    let mismatched = [private_offered("kit"), claimed(2, 1, "sol", 200)];
    assert_eq!(WorkState::replay(&stream(), &mismatched), Err(WorkError::WrongCaller));
}

#[test]
fn private_offer_decode_rejects_malformed_recipients_and_omits_none_from_snapshots() {
    let valid = serde_json::to_vec(&WorkPrivateOffered {
        offered: WorkOffered {
            scope: stream().scope().clone(),
            revision: 1,
            offer_id: OfferId::new("offer-1").unwrap(),
            role: RoleId::new("tester").unwrap(),
            correlation: CorrelationId::new("corr-1").unwrap(),
            evidence: EvidenceRef::new("ev-1").unwrap(),
            required_capabilities: vec![CapabilityId::new("payments.test").unwrap()],
            budget: Budget::new(10),
        },
        recipient: recipient("kit"),
    })
    .unwrap();
    let malformed = String::from_utf8(valid).unwrap().replace(
        PEER_ID,
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbG",
    );
    assert!(
        WorkEvent::decode(EventData::new(
            "trogonai.teams.work.v1alpha1.WorkPrivateOffered",
            malformed.as_bytes(),
        ))
        .is_err()
    );

    let legacy = serde_json::json!({
        "scope": null,
        "revision": null,
        "phase": { "kind": "Missing" }
    });
    let snapshot: WorkSnapshot = serde_json::from_value(legacy).unwrap();
    assert_eq!(snapshot.private_recipient, None);
    let encoded = serde_json::to_value(&snapshot).unwrap();
    assert!(encoded.get("private_recipient").is_none());

    let bound = WorkState::replay(&stream(), &[private_offered("kit")]).unwrap();
    let encoded_bound = serde_json::to_value(bound.snapshot()).unwrap();
    assert_eq!(encoded_bound["private_recipient"]["peer_id"], PEER_ID);
    assert_eq!(encoded_bound["private_recipient"]["agent_revision"], 3);
}

fn private_claimed_thrice() -> [WorkEvent; 4] {
    [
        private_offered("kit"),
        claimed(2, 1, "kit", 200),
        claimed(3, 2, "kit", 400),
        claimed(4, PRIVATE_WORK_ATTEMPT_LIMIT, "kit", 600),
    ]
}

fn cancelled(
    revision: u64,
    fencing_token: Option<u64>,
    caller: Option<&str>,
    failure: Option<PrivateWorkFailure>,
) -> WorkEvent {
    WorkEvent::Cancelled(WorkCancelled {
        scope: stream().scope().clone(),
        revision,
        fencing_token: fencing_token.map(|token| FencingToken::new(token).unwrap()),
        caller: caller.map(|id| CallerId::new(id).unwrap()),
        failure,
    })
}

#[test]
fn private_failure_serde_preserves_operator_cancellation_wire() {
    assert_eq!(PRIVATE_WORK_ATTEMPT_LIMIT, 3);

    let legacy = serde_json::json!({
        "scope": {
            "tenant_id": "tenant",
            "project_id": "shop",
            "team_id": "checkout",
            "task_id": "verify-retry"
        },
        "revision": 2,
        "fencing_token": null,
        "caller": null
    });
    let decoded: WorkCancelled = serde_json::from_value(legacy).unwrap();
    assert_eq!(decoded.failure, None);
    let encoded = serde_json::to_value(&decoded).unwrap();
    assert!(encoded.get("failure").is_none());

    let with_failure = WorkCancelled {
        scope: stream().scope().clone(),
        revision: 5,
        fencing_token: Some(FencingToken::new(PRIVATE_WORK_ATTEMPT_LIMIT).unwrap()),
        caller: Some(CallerId::new("kit").unwrap()),
        failure: Some(PrivateWorkFailure::RetriesExhausted),
    };
    assert_round_trips(WorkEvent::Cancelled(with_failure.clone()));
    let encoded_failure = serde_json::to_value(&with_failure).unwrap();
    assert_eq!(encoded_failure["failure"], "RetriesExhausted");

    let legacy_phase = serde_json::json!({
        "kind": "Cancelled",
        "offer_id": "offer-1",
        "role": "tester",
        "fencing_token": null,
        "caller": null
    });
    let phase: WorkPhase = serde_json::from_value(legacy_phase).unwrap();
    assert!(matches!(phase, WorkPhase::Cancelled { failure: None, .. }));
}

#[test]
fn private_delivery_failed_closes_offered_or_claimed_private_work() {
    TestCase::<CancelWork>::new()
        .given([private_offered("kit")])
        .when(
            CancelWork::offered(stream(), NonZeroU64::MIN, UnixMillis::new(1))
                .with_private_failure(PrivateWorkFailure::DeliveryFailed),
        )
        .then([cancelled(2, None, None, Some(PrivateWorkFailure::DeliveryFailed))]);

    let claimed_once = [private_offered("kit"), claimed(2, 1, "kit", 200)];
    TestCase::<CancelWork>::new()
        .given(claimed_once.clone())
        .when(
            CancelWork::claimed(
                stream(),
                NonZeroU64::new(2).unwrap(),
                FencingToken::INITIAL,
                CallerId::new("kit").unwrap(),
                UnixMillis::new(150),
            )
            .with_private_failure(PrivateWorkFailure::DeliveryFailed),
        )
        .then([cancelled(
            3,
            Some(1),
            Some("kit"),
            Some(PrivateWorkFailure::DeliveryFailed),
        )]);

    TestCase::<CancelWork>::new()
        .given([offered()])
        .when(
            CancelWork::offered(stream(), NonZeroU64::MIN, UnixMillis::new(1))
                .with_private_failure(PrivateWorkFailure::DeliveryFailed),
        )
        .then_error(WorkError::Conflict);

    TestCase::<CancelWork>::new()
        .given([private_offered("kit")])
        .when(CancelWork::offered(stream(), NonZeroU64::MIN, UnixMillis::new(1)))
        .then([cancelled(2, None, None, None)]);

    let closed = WorkState::replay(
        &stream(),
        &[
            private_offered("kit"),
            cancelled(2, None, None, Some(PrivateWorkFailure::DeliveryFailed)),
        ],
    )
    .unwrap();
    assert!(matches!(
        closed.phase(),
        WorkPhase::Cancelled {
            failure: Some(PrivateWorkFailure::DeliveryFailed),
            ..
        }
    ));
}

#[test]
fn private_retries_exhausted_requires_fence_limit_and_expired_lease() {
    let history = private_claimed_thrice();
    TestCase::<CancelWork>::new()
        .given(history.clone())
        .when(
            CancelWork::claimed(
                stream(),
                NonZeroU64::new(4).unwrap(),
                FencingToken::new(PRIVATE_WORK_ATTEMPT_LIMIT).unwrap(),
                CallerId::new("kit").unwrap(),
                UnixMillis::new(600),
            )
            .with_private_failure(PrivateWorkFailure::RetriesExhausted),
        )
        .then([cancelled(
            5,
            Some(PRIVATE_WORK_ATTEMPT_LIMIT),
            Some("kit"),
            Some(PrivateWorkFailure::RetriesExhausted),
        )]);

    TestCase::<CancelWork>::new()
        .given(history.clone())
        .when(
            CancelWork::claimed(
                stream(),
                NonZeroU64::new(4).unwrap(),
                FencingToken::new(PRIVATE_WORK_ATTEMPT_LIMIT).unwrap(),
                CallerId::new("kit").unwrap(),
                UnixMillis::new(599),
            )
            .with_private_failure(PrivateWorkFailure::RetriesExhausted),
        )
        .then_error(WorkError::ClaimHeld);

    let two_claims = [
        private_offered("kit"),
        claimed(2, 1, "kit", 200),
        claimed(3, 2, "kit", 400),
    ];
    TestCase::<CancelWork>::new()
        .given(two_claims)
        .when(
            CancelWork::claimed(
                stream(),
                NonZeroU64::new(3).unwrap(),
                FencingToken::new(2).unwrap(),
                CallerId::new("kit").unwrap(),
                UnixMillis::new(400),
            )
            .with_private_failure(PrivateWorkFailure::RetriesExhausted),
        )
        .then_error(WorkError::Conflict);

    TestCase::<CancelWork>::new()
        .given([private_offered("kit")])
        .when(
            CancelWork::offered(stream(), NonZeroU64::MIN, UnixMillis::new(1))
                .with_private_failure(PrivateWorkFailure::RetriesExhausted),
        )
        .then_error(WorkError::Conflict);

    let public = [
        offered(),
        claimed(2, 1, "kit", 200),
        claimed(3, 2, "kit", 400),
        claimed(4, 3, "kit", 600),
    ];
    TestCase::<CancelWork>::new()
        .given(public)
        .when(
            CancelWork::claimed(
                stream(),
                NonZeroU64::new(4).unwrap(),
                FencingToken::new(PRIVATE_WORK_ATTEMPT_LIMIT).unwrap(),
                CallerId::new("kit").unwrap(),
                UnixMillis::new(600),
            )
            .with_private_failure(PrivateWorkFailure::RetriesExhausted),
        )
        .then_error(WorkError::Conflict);

    TestCase::<CancelWork>::new()
        .given(history)
        .when(
            CancelWork::claimed(
                stream(),
                NonZeroU64::new(4).unwrap(),
                FencingToken::new(PRIVATE_WORK_ATTEMPT_LIMIT).unwrap(),
                CallerId::new("sol").unwrap(),
                UnixMillis::new(600),
            )
            .with_private_failure(PrivateWorkFailure::RetriesExhausted),
        )
        .then_error(WorkError::WrongCaller);
}

#[test]
fn private_failure_replay_rejects_impossible_closures_without_trusted_time() {
    let exhausted = [
        private_offered("kit"),
        claimed(2, 1, "kit", 200),
        claimed(3, 2, "kit", 400),
        claimed(4, PRIVATE_WORK_ATTEMPT_LIMIT, "kit", 600),
        cancelled(
            5,
            Some(PRIVATE_WORK_ATTEMPT_LIMIT),
            Some("kit"),
            Some(PrivateWorkFailure::RetriesExhausted),
        ),
    ];
    let state = WorkState::replay(&stream(), &exhausted).unwrap();
    assert!(matches!(
        state.phase(),
        WorkPhase::Cancelled {
            failure: Some(PrivateWorkFailure::RetriesExhausted),
            fencing_token: Some(token),
            ..
        } if token.get() == PRIVATE_WORK_ATTEMPT_LIMIT
    ));

    let early_retries = [
        private_offered("kit"),
        claimed(2, 1, "kit", 200),
        cancelled(3, Some(1), Some("kit"), Some(PrivateWorkFailure::RetriesExhausted)),
    ];
    assert_eq!(WorkState::replay(&stream(), &early_retries), Err(WorkError::Conflict));

    let public_delivery = [
        offered(),
        cancelled(2, None, None, Some(PrivateWorkFailure::DeliveryFailed)),
    ];
    assert_eq!(WorkState::replay(&stream(), &public_delivery), Err(WorkError::Conflict));

    let stale = [
        private_offered("kit"),
        claimed(2, 1, "kit", 200),
        cancelled(3, Some(2), Some("kit"), Some(PrivateWorkFailure::DeliveryFailed)),
    ];
    assert_eq!(WorkState::replay(&stream(), &stale), Err(WorkError::StaleFence));
}
