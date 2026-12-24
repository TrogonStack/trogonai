use std::time::{Duration, UNIX_EPOCH};

use serde_json::json;
use trogon_sandbox_contract::{
    DispatchAttemptId, DispatchTarget, GitCredentialOperation, GitRepositoryUrl, LeaseAccounting, LeaseAttemptIdentity,
    LeaseDispatchAttempt, LeaseEpoch, LeaseId, LeaseRecord, LeaseReleasedReason, LeaseRequestKey, LeaseStatus,
    ProviderKind, PullSecretId, TenantId, WorkerId,
};
use trogon_sandbox_credential_broker::GitCredentialBinding;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn binding() -> Result<GitCredentialBinding, Box<dyn std::error::Error>> {
    Ok(GitCredentialBinding {
        tenant: TenantId::new("acme")?,
        attempt: LeaseAttemptIdentity {
            lease_id: LeaseId::new("lease-1"),
            provider: ProviderKind::Daytona,
            target: DispatchTarget {
                worker_id: WorkerId::new("w1")?,
                attempt_id: DispatchAttemptId::new("a1")?,
                epoch: Some(LeaseEpoch::new(3)?),
            },
        },
        reference: PullSecretId::new("ref"),
        repository: GitRepositoryUrl::try_from("https://git.example.test/team/project.git".to_string())?,
        operation: GitCredentialOperation::Fetch,
    })
}

/// A running lease that `binding()` permits, until a test spoils one field.
fn running_record() -> Result<LeaseRecord, Box<dyn std::error::Error>> {
    let time = |secs: u64| json!({ "secs_since_epoch": secs, "nanos_since_epoch": 0 });
    let mut record: LeaseRecord = serde_json::from_value(json!({
        "lease_id": "lease-1",
        "tenant": "acme",
        "provider": "daytona",
        "status": "running",
        "created_at": time(1),
        "deadline": time(1000),
        "worker_id": "w1",
        "epoch": 3,
        "spec": {
            "image": { "kind": "registry", "reference": { "registry": "ghcr.io", "repository": "acme/app" } },
            "workspace": { "empty": {} },
            "cpu_seconds": 10,
            "memory_mib": 512,
            "env": {},
            "privileged": false,
            "boot_mode": "entrypoint_default",
        },
    }))?;
    record.dispatch_attempt = Some(LeaseDispatchAttempt {
        id: DispatchAttemptId::new("a1")?,
        epoch: Some(LeaseEpoch::new(3)?),
        idempotency_key: LeaseRequestKey::new("opaque-key")?,
        accounting: LeaseAccounting::Tenant,
        required_cpu_time_limit: Default::default(),
        cleanup_reason: None,
        cleanup_started_at: None,
        sandbox_lost: false,
        pending_dispatch: None,
    });
    Ok(record)
}

fn now() -> std::time::SystemTime {
    UNIX_EPOCH + Duration::from_secs(10)
}

#[test]
fn a_running_attempt_with_no_cleanup_is_permitted() -> TestResult {
    assert!(binding()?.permits_lease(&running_record()?, now()));
    Ok(())
}

#[test]
fn an_attempt_that_started_cleanup_is_not_permitted_by_either_field() -> TestResult {
    let binding = binding()?;
    let mut reason_only = running_record()?;
    if let Some(attempt) = reason_only.dispatch_attempt.as_mut() {
        attempt.cleanup_reason = Some(LeaseReleasedReason::Failed);
    }
    assert!(!binding.permits_lease(&reason_only, now()));

    let mut started_only = running_record()?;
    if let Some(attempt) = started_only.dispatch_attempt.as_mut() {
        attempt.cleanup_started_at = Some(now());
    }
    assert!(!binding.permits_lease(&started_only, now()));
    Ok(())
}

#[test]
fn only_a_running_lease_is_permitted_even_when_it_has_not_stopped() -> TestResult {
    let binding = binding()?;
    for status in [
        LeaseStatus::Pending,
        LeaseStatus::Paused,
        LeaseStatus::Suspending,
        LeaseStatus::Suspended,
        LeaseStatus::Waking,
        LeaseStatus::Cancelling,
        LeaseStatus::Released,
        LeaseStatus::Failed,
    ] {
        let mut record = running_record()?;
        record.status = status;
        assert!(!binding.permits_lease(&record, now()), "{status:?}");
    }
    Ok(())
}
