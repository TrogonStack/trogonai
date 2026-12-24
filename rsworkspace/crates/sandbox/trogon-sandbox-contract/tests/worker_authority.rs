use serde_json::json;
use trogon_sandbox_contract::{
    DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseEpoch, LeaseId, LostLeaseAnswer, LostLeaseOutcome,
    OwnedLease, ProviderKind, WorkerAuthorityRequest, WorkerAuthorityResponse, WorkerId,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn request_round_trips() -> TestResult {
    let request = WorkerAuthorityRequest {
        worker_id: WorkerId::new("worker-1")?,
        lease_ids: vec![LeaseId::new("a"), LeaseId::new("b")],
        lost: Vec::new(),
    };
    let value = json!({ "worker_id": "worker-1", "lease_ids": ["a", "b"] });

    assert_eq!(serde_json::to_value(&request)?, value);
    assert_eq!(serde_json::from_value::<WorkerAuthorityRequest>(value)?, request);
    Ok(())
}

#[test]
fn owned_lease_omits_an_absent_epoch() -> TestResult {
    let legacy = OwnedLease {
        lease_id: LeaseId::new("a"),
        epoch: None,
    };
    let current = OwnedLease {
        lease_id: LeaseId::new("b"),
        epoch: Some(LeaseEpoch::FIRST),
    };

    assert_eq!(serde_json::to_value(&legacy)?, json!({ "lease_id": "a" }));
    assert_eq!(
        serde_json::from_value::<OwnedLease>(json!({ "lease_id": "a" }))?,
        legacy
    );
    assert_eq!(serde_json::to_value(&current)?, json!({ "lease_id": "b", "epoch": 1 }));
    assert_eq!(
        serde_json::from_value::<OwnedLease>(json!({ "lease_id": "b", "epoch": 1 }))?,
        current
    );
    Ok(())
}

#[test]
fn owned_lease_rejects_a_zero_epoch() -> TestResult {
    let error = serde_json::from_value::<OwnedLease>(json!({ "lease_id": "a", "epoch": 0 }))
        .err()
        .ok_or("expected error")?;

    assert_eq!(error.classify(), serde_json::error::Category::Data);
    Ok(())
}

#[test]
fn response_defaults_not_assigned_and_round_trips() -> TestResult {
    let sparse: WorkerAuthorityResponse = serde_json::from_value(json!({ "owned": [] }))?;
    assert_eq!(sparse, WorkerAuthorityResponse::default());

    let response = WorkerAuthorityResponse {
        owned: vec![OwnedLease {
            lease_id: LeaseId::new("a"),
            epoch: Some(LeaseEpoch::FIRST),
        }],
        not_assigned: vec![LeaseId::new("b")],
        lost: Vec::new(),
    };
    let value = json!({ "owned": [{ "lease_id": "a", "epoch": 1 }], "not_assigned": ["b"] });

    assert_eq!(serde_json::to_value(&response)?, value);
    assert_eq!(serde_json::from_value::<WorkerAuthorityResponse>(value)?, response);
    Ok(())
}

fn lost_attempt() -> Result<LeaseAttemptIdentity, Box<dyn std::error::Error>> {
    Ok(LeaseAttemptIdentity {
        lease_id: LeaseId::new("gone"),
        provider: ProviderKind::Daytona,
        target: DispatchTarget {
            worker_id: WorkerId::new("worker-1")?,
            attempt_id: DispatchAttemptId::new("attempt-1")?,
            epoch: Some(LeaseEpoch::FIRST),
        },
    })
}

fn lost_attempt_json() -> serde_json::Value {
    json!({
        "lease_id": "gone",
        "provider": "daytona",
        "target": { "worker_id": "worker-1", "attempt_id": "attempt-1", "epoch": 1 }
    })
}

#[test]
fn request_carries_lost_attempts() -> TestResult {
    let request = WorkerAuthorityRequest {
        worker_id: WorkerId::new("worker-1")?,
        lease_ids: Vec::new(),
        lost: vec![lost_attempt()?],
    };
    let value = json!({ "worker_id": "worker-1", "lease_ids": [], "lost": [lost_attempt_json()] });

    assert_eq!(serde_json::to_value(&request)?, value);
    assert_eq!(serde_json::from_value::<WorkerAuthorityRequest>(value)?, request);
    Ok(())
}

#[test]
fn request_without_lost_attempts_reads_as_none() -> TestResult {
    let request: WorkerAuthorityRequest =
        serde_json::from_value(json!({ "worker_id": "worker-1", "lease_ids": ["a"] }))?;
    assert!(request.lost.is_empty());
    Ok(())
}

#[test]
fn response_answers_each_lost_attempt() -> TestResult {
    let response = WorkerAuthorityResponse {
        owned: Vec::new(),
        not_assigned: Vec::new(),
        lost: vec![LostLeaseAnswer {
            identity: lost_attempt()?,
            outcome: LostLeaseOutcome::Releasing,
        }],
    };
    let value = json!({
        "owned": [],
        "not_assigned": [],
        "lost": [{ "identity": lost_attempt_json(), "outcome": "releasing" }]
    });

    assert_eq!(serde_json::to_value(&response)?, value);
    assert_eq!(serde_json::from_value::<WorkerAuthorityResponse>(value)?, response);
    Ok(())
}

#[test]
fn lost_lease_outcomes_use_snake_case_strings() -> TestResult {
    for (outcome, text) in [
        (LostLeaseOutcome::Releasing, "releasing"),
        (LostLeaseOutcome::Ended, "ended"),
        (LostLeaseOutcome::Unknown, "unknown"),
        (LostLeaseOutcome::Retry, "retry"),
    ] {
        assert_eq!(serde_json::to_value(outcome)?, json!(text));
        assert_eq!(serde_json::from_value::<LostLeaseOutcome>(json!(text))?, outcome);
    }
    assert!(serde_json::from_value::<LostLeaseOutcome>(json!("released")).is_err());
    Ok(())
}
