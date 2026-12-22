use trogon_sandbox_contract::{DispatchAttemptId, DispatchTarget, LeaseEpoch, WorkerId};

use super::*;

fn owner() -> anyhow::Result<Owner> {
    Ok(Owner {
        tenant: TenantId::new("destroyed-custody-tenant")?,
        lease_id: LeaseId::new("destroyed-custody-lease"),
        container_id: "a".repeat(64),
        worker_id: "destroyed-custody-worker".into(),
        registration_id: crate::fresh_id::fresh_id(),
        target: Some(DispatchTarget {
            worker_id: WorkerId::new("destroyed-custody-worker")?,
            attempt_id: DispatchAttemptId::new("destroyed-custody-attempt")?,
            epoch: Some(LeaseEpoch::FIRST),
        }),
    })
}

fn native() -> NativeIdentity {
    NativeIdentity {
        helper_pid: 10,
        helper_start_time: 1,
        root_pid: 11,
        root_start_time: 2,
        process_group: 11,
        session: 11,
        artifact_digest: "c".repeat(64),
        protocol: sandbox_command_supervisor::protocol::VERSION,
    }
}

fn bound_record() -> anyhow::Result<Record> {
    let key = LaunchKey::new("destroyed-custody-key")?;
    let mut record = Record::reserved(
        owner()?,
        &key,
        "b".repeat(64),
        ExecutionId::new(crate::fresh_id::fresh_id()),
        false,
    );
    record.native = Some(native());
    record.phase = Phase::Running;
    record.cancel_requested = true;
    Ok(record)
}

#[test]
fn a_destroyed_custody_settles_canceled_without_a_native_binding() -> anyhow::Result<()> {
    let destroyed = bound_record()?.destroyed()?;
    assert!(matches!(destroyed.phase, Phase::Canceled));
    assert!(destroyed.native.is_none());
    assert!(destroyed.absence.is_none());
    assert!(destroyed.cancel_requested);
    assert!(destroyed.destroyed);
    // A launch that failed before starting ends canceled too, but without a destroyed receipt: its canceled
    // reply must not claim an execution identity it never had.
    let key = LaunchKey::new("failed-custody-key")?;
    let mut failed = Record::reserved(
        owner()?,
        &key,
        "b".repeat(64),
        ExecutionId::new(crate::fresh_id::fresh_id()),
        false,
    );
    failed.cancel_requested = true;
    failed.phase = Phase::Canceled;
    failed.validate()?;
    assert!(!failed.destroyed);
    Ok(())
}

#[test]
fn only_a_canceled_live_launch_with_a_destroyed_supervisor_can_be_retired() -> anyhow::Result<()> {
    // No cancellation was asked for, so the launch was not retired on request.
    let mut unrequested = bound_record()?;
    unrequested.cancel_requested = false;
    assert!(unrequested.destroyed().is_err());
    // No native binding was established, so no supervisor was destroyed.
    let mut unbound = bound_record()?;
    unbound.native = None;
    assert!(unbound.destroyed().is_err());
    // An already-settled record can never be retired again.
    let mut settled = bound_record()?;
    settled.phase = Phase::Canceled;
    assert!(settled.destroyed().is_err());
    Ok(())
}
