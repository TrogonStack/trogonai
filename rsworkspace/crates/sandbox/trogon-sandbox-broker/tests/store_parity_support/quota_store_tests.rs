use std::error::Error;
use std::mem::discriminant;
use std::time::SystemTime;

use async_nats::jetstream;
use proptest::prelude::*;
use proptest::test_runner::TestCaseError;
use trogon_sandbox_broker::quota::{
    AttemptQuotaReservation, InMemoryQuotaStore, NatsKvQuotaStore, QuotaLimits, QuotaRecord, QuotaStore, SnapshotCaps,
    SnapshotUsage,
};
use trogon_sandbox_contract::{
    DispatchAttemptId, LeaseAccounting, LeaseError, LeaseId, SnapshotAccountingDisposition, SnapshotAccountingRefusal,
    SnapshotAccountingResponse, SnapshotPublished, TenantId,
};

use crate::runner;
use crate::snapshot_registration_support::registered;

/// `a:b` and `a_b` shared a key in the legacy layout.
const TENANTS: [&str; 2] = ["a:b", "a_b"];

#[derive(Debug, Clone)]
struct Attempt {
    id: usize,
    cpu: u32,
    wall: u32,
    accounting: LeaseAccounting,
}

/// The quota record's legacy snapshot counters are left out: nothing in the broker changes them any more, and reading
/// a record that has them quarantines the tenant in buckets every case shares. Snapshots are charged to the snapshot
/// accounting store instead, through `PublishSnapshot`, which registers and publishes a new snapshot of that size.
#[derive(Debug, Clone)]
enum Step {
    CheckAndReserve { cpu: u32, wall: u32, limits: QuotaLimits },
    Release { cpu: u32, wall: u32 },
    RefundRelease { lease: usize, cpu: u32, wall: u32 },
    ReserveAttempt { attempt: Attempt, limits: QuotaLimits },
    ReleaseAttempt { attempt: Attempt, limits: QuotaLimits },
    CheckActiveLeaseCap { limits: QuotaLimits },
    IncrementActiveLeases,
    DecrementActiveLeases,
    CheckPrewarmDispatch { cpu: u32, limits: QuotaLimits },
    RecordPrewarmDispatch { cpu: u32 },
    RecordPrewarmRelease { cpu: u32 },
    PublishSnapshot { bytes: u64, limits: QuotaLimits },
}

/// The configured caps.
const CAPS: [QuotaLimits; 2] = [
    QuotaLimits {
        cpu: 10,
        wall: 20,
        active: 2,
        prewarm_count: 1,
        prewarm_cpu: 10,
        snapshot: SnapshotCaps { count: 2, bytes: 1_000 },
        max_lease_lifetime_seconds: 3_600,
    },
    QuotaLimits {
        cpu: 15,
        wall: 15,
        active: 3,
        prewarm_count: 2,
        prewarm_cpu: 20,
        snapshot: SnapshotCaps { count: 3, bytes: 1_500 },
        max_lease_lifetime_seconds: 3_600,
    },
];

/// Limits differ between checks, as when the configuration changes mid-month: records hold only usage, so every
/// check must be decided by the caps it is given.
fn limits() -> impl Strategy<Value = QuotaLimits> {
    proptest::sample::select(&CAPS[..])
}

fn attempt() -> impl Strategy<Value = Attempt> {
    let accounting = prop_oneof![3 => Just(LeaseAccounting::Tenant), 1 => Just(LeaseAccounting::Prewarm)];
    // The largest size is over every cap, so a tenant's first attempt can be refused.
    let size = prop_oneof![5 => 1..=2_u32, 1 => Just(6_u32)];
    (0..4_usize, size, accounting).prop_map(|(id, size, accounting)| Attempt {
        id,
        cpu: 3 * size,
        wall: 4 * size,
        accounting,
    })
}

fn step() -> impl Strategy<Value = Step> {
    let cost = prop_oneof![5 => 0..=6_u32, 1 => Just(21_u32)];
    prop_oneof![
        3 => (cost.clone(), cost.clone(), limits()).prop_map(|(cpu, wall, limits)| Step::CheckAndReserve { cpu, wall, limits }),
        1 => (cost.clone(), cost.clone()).prop_map(|(cpu, wall)| Step::Release { cpu, wall }),
        2 => (0..3_usize, cost.clone(), cost.clone()).prop_map(|(lease, cpu, wall)| Step::RefundRelease { lease, cpu, wall }),
        4 => (attempt(), limits()).prop_map(|(attempt, limits)| Step::ReserveAttempt { attempt, limits }),
        4 => (attempt(), limits()).prop_map(|(attempt, limits)| Step::ReleaseAttempt { attempt, limits }),
        1 => limits().prop_map(|limits| Step::CheckActiveLeaseCap { limits }),
        1 => Just(Step::IncrementActiveLeases),
        1 => Just(Step::DecrementActiveLeases),
        1 => (cost.clone(), limits()).prop_map(|(cpu, limits)| Step::CheckPrewarmDispatch { cpu, limits }),
        1 => cost.clone().prop_map(|cpu| Step::RecordPrewarmDispatch { cpu }),
        1 => cost.prop_map(|cpu| Step::RecordPrewarmRelease { cpu }),
        // Mostly small, so the count cap is reached as often as the bytes cap.
        4 => (prop_oneof![3 => Just(100_u64), 1 => Just(400), 1 => Just(1_200)], limits())
            .prop_map(|(bytes, limits)| Step::PublishSnapshot { bytes, limits }),
    ]
}

/// What a step told its caller. Error messages name the backend, so only the kind of error is compared.
#[derive(Debug, PartialEq)]
enum Answer {
    Done,
    Applied(bool),
    Refused(std::mem::Discriminant<LeaseError>),
    Failed,
    /// The disposition, not the response: the generation in it is minted by each store.
    Snapshot(Result<SnapshotAccountingDisposition, SnapshotAccountingRefusal>),
}

fn admitted(outcome: Result<(), LeaseError>) -> Answer {
    match outcome {
        Ok(()) => Answer::Done,
        Err(error) => Answer::Refused(discriminant(&error)),
    }
}

fn recorded<E>(outcome: Result<(), E>) -> Answer {
    outcome.map_or(Answer::Failed, |()| Answer::Done)
}

fn applied<E>(outcome: Result<bool, E>) -> Answer {
    outcome.map_or(Answer::Failed, Answer::Applied)
}

fn reservation(
    tenant: &TenantId,
    attempt: &Attempt,
    created_at: SystemTime,
) -> Result<AttemptQuotaReservation, TestCaseError> {
    Ok(AttemptQuotaReservation {
        tenant: tenant.clone(),
        attempt_id: DispatchAttemptId::new(format!("attempt-{}", attempt.id))?,
        created_at,
        cpu_seconds: attempt.cpu,
        wall_seconds: attempt.wall,
        accounting: attempt.accounting,
    })
}

/// Registers snapshot `index` of `tenant` with `store`, as the snapshot builder does before it publishes.
async fn registered_snapshot(
    store: &dyn QuotaStore,
    tenant: &TenantId,
    index: usize,
    bytes: u64,
) -> Result<SnapshotPublished, TestCaseError> {
    let event = serde_json::from_value(serde_json::json!({
        "lease_id": format!("snapshot-lease-{index}"), "digest": format!("sha256:{index:064x}"),
        "artifact_type": "sandbox_rootfs_v1", "tenant": tenant, "bytes": bytes,
        "generation": "01ARZ3NDEKTSV4RRFFQ69G5FAV",
    }))?;
    registered(store, event)
        .await
        .map_err(|error| TestCaseError::fail(error.to_string()))
}

async fn snapshot_usage(store: &dyn QuotaStore, tenant: &TenantId) -> Result<Option<SnapshotUsage>, TestCaseError> {
    let accounting = store
        .snapshot_store()
        .ok_or_else(|| TestCaseError::fail("no snapshot store"))?;
    accounting
        .usage(tenant)
        .await
        .map_err(|refusal| TestCaseError::fail(format!("usage: {refusal:?}")))
}

async fn publish(store: &dyn QuotaStore, event: &SnapshotPublished, caps: SnapshotCaps) -> Answer {
    Answer::Snapshot(
        match store
            .confirm_snapshot_publication(event, caps)
            .await
            .map(|confirmed| confirmed.response)
        {
            Ok(SnapshotAccountingResponse::Committed { disposition, .. }) => Ok(disposition),
            Ok(SnapshotAccountingResponse::Refused { reason }) | Err(reason) => Err(reason),
        },
    )
}

/// Applies `step`, the `index`th of its case. A snapshot is charged to `snapshot_tenant`, which no other case shares,
/// because snapshot accounting lives in one bucket for the whole server.
async fn apply(
    store: &dyn QuotaStore,
    tenant: &TenantId,
    snapshot_tenant: &TenantId,
    index: usize,
    step: &Step,
    at: SystemTime,
) -> Result<Answer, TestCaseError> {
    Ok(match step {
        Step::CheckAndReserve { cpu, wall, limits } => {
            admitted(store.check_and_reserve(tenant, *cpu, *wall, limits).await)
        }
        Step::Release { cpu, wall } => recorded(store.release(tenant, *cpu, *wall).await),
        Step::RefundRelease { lease, cpu, wall } => {
            let lease = LeaseId::new(format!("lease-{lease}"));
            applied(store.refund_release(tenant, &lease, at, *cpu, *wall).await)
        }
        Step::ReserveAttempt { attempt, limits } => {
            let reservation = reservation(tenant, attempt, at)?;
            admitted(store.reserve_attempt(&reservation, limits).await)
        }
        Step::ReleaseAttempt { attempt, limits } => {
            let reservation = reservation(tenant, attempt, at)?;
            applied(store.release_attempt(&reservation, limits).await)
        }
        Step::CheckActiveLeaseCap { limits } => admitted(store.check_active_lease_cap(tenant, limits).await),
        Step::IncrementActiveLeases => recorded(store.increment_active_leases(tenant).await),
        Step::DecrementActiveLeases => recorded(store.decrement_active_leases(tenant).await),
        Step::CheckPrewarmDispatch { cpu, limits } => {
            admitted(store.check_prewarm_dispatch(tenant, *cpu, limits).await)
        }
        Step::RecordPrewarmDispatch { cpu } => recorded(store.record_prewarm_dispatch(tenant, *cpu).await),
        Step::RecordPrewarmRelease { cpu } => recorded(store.record_prewarm_release(tenant, *cpu).await),
        Step::PublishSnapshot { bytes, limits } => {
            let event = registered_snapshot(store, snapshot_tenant, index, *bytes).await?;
            publish(store, &event, limits.snapshot).await
        }
    })
}

/// Whether a check against the usage in `before` and `snapshots` should refuse, judged only by the caps the step
/// carries. `None` for steps that do not check a cap, and for attempts, whose receipts decide as much as the caps.
fn refused_by_caps(step: &Step, before: Option<&QuotaRecord>, snapshots: Option<&SnapshotUsage>) -> Option<bool> {
    let empty = QuotaRecord::default();
    let used = before.unwrap_or(&empty);
    match step {
        Step::PublishSnapshot { bytes, limits } => {
            let held = snapshots.cloned().unwrap_or_default();
            Some(
                held.count_used.saturating_add(1) > limits.snapshot.count
                    || held.bytes_used.saturating_add(*bytes) > limits.snapshot.bytes,
            )
        }
        Step::CheckAndReserve { cpu, wall, limits } => Some(
            used.cpu_seconds_used.saturating_add(*cpu) > limits.cpu
                || used.wall_seconds_used.saturating_add(*wall) > limits.wall,
        ),
        Step::CheckActiveLeaseCap { limits } => Some(used.active_leases >= limits.active),
        Step::CheckPrewarmDispatch { cpu, limits } => Some(
            used.prewarm.active_count.saturating_add(1) > limits.prewarm_count
                || used.prewarm.total_cpu_seconds.saturating_add(u64::from(*cpu)) > limits.prewarm_cpu,
        ),
        _ => None,
    }
}

/// Stored records hold usage only: no field of the encoded record names a cap.
fn holds_no_caps(record: &serde_json::Value) -> bool {
    fn walk(value: &serde_json::Value) -> bool {
        match value {
            serde_json::Value::Object(fields) => {
                fields.iter().all(|(name, value)| !name.contains("cap") && walk(value))
            }
            serde_json::Value::Array(items) => items.iter().all(walk),
            _ => true,
        }
    }
    walk(record)
}

/// A record as JSON without the Unix seconds its refund receipts were written at, which differ between stores.
fn comparable(record: Option<QuotaRecord>) -> Result<Option<serde_json::Value>, TestCaseError> {
    record
        .map(|mut record| {
            record.refunded_releases.values_mut().for_each(|at| *at = 0);
            Ok(serde_json::to_value(record)?)
        })
        .transpose()
}

async fn agree(jetstream: jetstream::Context, bucket: String, steps: Vec<(usize, Step)>) -> Result<(), TestCaseError> {
    let memory = InMemoryQuotaStore::new();
    let nats = NatsKvQuotaStore::new(jetstream, &bucket).await?;
    let at = SystemTime::now();
    let tenants = TENANTS
        .iter()
        .map(|tenant| TenantId::new(*tenant))
        .collect::<Result<Vec<_>, _>>()?;
    // One tenant for every snapshot in the case, so publications accumulate up to the caps.
    let snapshot_tenant = &TenantId::new(&bucket)?;
    for (index, (tenant, step)) in steps.iter().enumerate() {
        let tenant = &tenants[*tenant];
        let publishes = matches!(step, Step::PublishSnapshot { .. });
        let before = memory.quota_record(tenant).await?;
        let snapshots = if publishes {
            snapshot_usage(&memory, snapshot_tenant).await?
        } else {
            None
        };
        let from_memory = apply(&memory, tenant, snapshot_tenant, index, step, at).await?;
        let from_nats = apply(&nats, tenant, snapshot_tenant, index, step, at).await?;
        prop_assert_eq!(&from_memory, &from_nats, "answers (memory, nats) to {:?}", step);
        if publishes {
            let (from_memory, from_nats) = tokio::try_join!(
                snapshot_usage(&memory, snapshot_tenant),
                snapshot_usage(&nats, snapshot_tenant)
            )?;
            prop_assert_eq!(from_memory, from_nats, "snapshot usage (memory, nats) after {:?}", step);
        }
        if let Some(refused) = refused_by_caps(step, before.as_ref(), snapshots.as_ref()) {
            prop_assert_eq!(
                refused,
                !matches!(from_memory, Answer::Done | Answer::Snapshot(Ok(_))),
                "{:?} against {:?} and {:?} was not decided by the caps it carried",
                step,
                before,
                snapshots
            );
        }
        for tenant in &tenants {
            let (from_memory, from_nats) = tokio::try_join!(memory.quota_record(tenant), nats.quota_record(tenant))?;
            let (from_memory, from_nats) = (comparable(from_memory)?, comparable(from_nats)?);
            prop_assert!(
                from_memory.iter().chain(&from_nats).all(holds_no_caps),
                "records (memory, nats) of {} after {:?} hold caps: {:?}, {:?}",
                tenant.as_str(),
                step,
                from_memory,
                from_nats
            );
            prop_assert_eq!(
                from_memory,
                from_nats,
                "records (memory, nats) of {} after {:?}",
                tenant.as_str(),
                step
            );
        }
    }
    for tenant in &tenants {
        prop_assert_eq!(
            memory.active_lease_count(tenant).await?,
            nats.active_lease_count(tenant).await?
        );
    }
    Ok(())
}

#[test]
fn the_quota_stores_agree() -> Result<(), Box<dyn Error>> {
    runner::run(proptest::collection::vec((0..TENANTS.len(), step()), 1..24), agree)
}
