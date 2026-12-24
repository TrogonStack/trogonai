use serde_json::{Value, json};
use trogon_sandbox_contract::{
    DispatchAttemptId, LeaseAccounting, LeaseDispatchAttempt, LeaseRecord, LeaseReleasedReason, LeaseRequestKey,
    LeaseStatus,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn time(secs: u64) -> Value {
    json!({ "secs_since_epoch": secs, "nanos_since_epoch": 0 })
}

fn attempt(
    cleanup_reason: Option<LeaseReleasedReason>,
    cleanup_started_at: Option<std::time::SystemTime>,
) -> Result<LeaseDispatchAttempt, Box<dyn std::error::Error>> {
    Ok(LeaseDispatchAttempt {
        id: DispatchAttemptId::new("a1")?,
        epoch: None,
        idempotency_key: LeaseRequestKey::new("opaque-key")?,
        accounting: LeaseAccounting::Tenant,
        required_cpu_time_limit: Default::default(),
        cleanup_reason,
        cleanup_started_at,
        sandbox_lost: false,
        pending_dispatch: None,
    })
}

fn record(status: LeaseStatus) -> Result<LeaseRecord, Box<dyn std::error::Error>> {
    Ok(serde_json::from_value(json!({
        "lease_id": "lease-1",
        "tenant": "acme",
        "provider": "mock",
        "status": serde_json::to_value(status)?,
        "created_at": time(1),
        "deadline": time(2),
        "spec": {
            "image": { "kind": "registry", "reference": { "registry": "ghcr.io", "repository": "acme/app" } },
            "workspace": { "empty": {} },
            "cpu_seconds": 10,
            "memory_mib": 512,
            "env": {},
            "privileged": false,
            "boot_mode": "entrypoint_default",
        },
    }))?)
}

const STOPPED: [LeaseStatus; 3] = [LeaseStatus::Cancelling, LeaseStatus::Released, LeaseStatus::Failed];
const LIVE: [LeaseStatus; 6] = [
    LeaseStatus::Pending,
    LeaseStatus::Running,
    LeaseStatus::Paused,
    LeaseStatus::Suspending,
    LeaseStatus::Suspended,
    LeaseStatus::Waking,
];

#[test]
fn only_a_status_reached_by_stopping_is_stopped() {
    assert!(STOPPED.into_iter().all(LeaseStatus::is_stopped));
    assert!(!LIVE.into_iter().any(LeaseStatus::is_stopped));
}

#[test]
fn an_attempt_has_started_cleanup_once_either_field_is_set() -> TestResult {
    let at = std::time::UNIX_EPOCH;
    assert!(!attempt(None, None)?.cleanup_started());
    assert!(attempt(Some(LeaseReleasedReason::Failed), None)?.cleanup_started());
    assert!(attempt(None, Some(at))?.cleanup_started());
    assert!(attempt(Some(LeaseReleasedReason::Failed), Some(at))?.cleanup_started());
    Ok(())
}

#[test]
fn a_lease_is_stopped_by_its_status_or_its_attempts_cleanup() -> TestResult {
    for status in STOPPED {
        assert!(record(status)?.is_stopped(), "{status:?}");
    }
    for status in LIVE {
        let mut lease = record(status)?;
        assert!(!lease.is_stopped(), "{status:?} without an attempt");
        lease.dispatch_attempt = Some(attempt(None, None)?);
        assert!(!lease.is_stopped(), "{status:?} with a clean attempt");
        lease.dispatch_attempt = Some(attempt(Some(LeaseReleasedReason::Failed), None)?);
        assert!(lease.is_stopped(), "{status:?} with a cleanup reason");
        lease.dispatch_attempt = Some(attempt(None, Some(std::time::UNIX_EPOCH))?);
        assert!(lease.is_stopped(), "{status:?} with a cleanup start");
    }
    let mut released = record(LeaseStatus::Released)?;
    released.dispatch_attempt = Some(attempt(None, None)?);
    assert!(released.is_stopped(), "a stopped status needs no attempt cleanup");
    Ok(())
}
