use std::error::Error;
use std::mem::discriminant;
use std::time::SystemTime;

use async_nats::jetstream;
use proptest::prelude::*;
use proptest::test_runner::TestCaseError;
use trogon_sandbox_broker::quota::{
    AttemptQuotaLimits, AttemptQuotaReservation, InMemoryQuotaStore, NatsKvQuotaStore, QuotaRecord, QuotaStore,
};
use trogon_sandbox_contract::{DispatchAttemptId, LeaseAccounting, LeaseError, LeaseId, TenantId};

use crate::runner;

/// `a:b` and `a_b` shared a key in the legacy layout.
const TENANTS: [&str; 2] = ["a:b", "a_b"];

#[derive(Debug, Clone)]
struct Attempt {
    id: usize,
    cpu: u32,
    wall: u32,
    accounting: LeaseAccounting,
}

/// The snapshot counters are left out: nothing in the broker changes them any more, and reading a record that has
/// them quarantines the tenant in buckets every case shares.
#[derive(Debug, Clone)]
enum Step {
    CheckAndReserve {
        cpu: u32,
        wall: u32,
        limits: AttemptQuotaLimits,
    },
    Release {
        cpu: u32,
        wall: u32,
    },
    RefundRelease {
        lease: usize,
        cpu: u32,
        wall: u32,
        limits: AttemptQuotaLimits,
    },
    ReserveAttempt {
        attempt: Attempt,
        limits: AttemptQuotaLimits,
    },
    ReleaseAttempt {
        attempt: Attempt,
        limits: AttemptQuotaLimits,
    },
    CheckActiveLeaseCap,
    IncrementActiveLeases {
        limits: AttemptQuotaLimits,
    },
    DecrementActiveLeases,
    CheckPrewarmDispatch {
        cpu: u32,
    },
    RecordPrewarmDispatch {
        cpu: u32,
        limits: AttemptQuotaLimits,
    },
    RecordPrewarmRelease {
        cpu: u32,
    },
}

/// The configured caps, as (cpu, wall, active).
const CAPS: [(u32, u32, u32); 2] = [(10, 20, 2), (15, 15, 3)];

/// Limits differ between calls because a tenant's first charge fixes the caps of its record: the two stores must
/// agree on which call that was.
fn limits() -> impl Strategy<Value = AttemptQuotaLimits> {
    proptest::sample::select(&CAPS[..]).prop_map(|(cpu, wall, active)| AttemptQuotaLimits {
        cpu,
        wall,
        active,
        max_lease_lifetime_seconds: 3_600,
    })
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
        2 => (0..3_usize, cost.clone(), cost.clone(), limits()).prop_map(|(lease, cpu, wall, limits)| Step::RefundRelease { lease, cpu, wall, limits }),
        4 => (attempt(), limits()).prop_map(|(attempt, limits)| Step::ReserveAttempt { attempt, limits }),
        4 => (attempt(), limits()).prop_map(|(attempt, limits)| Step::ReleaseAttempt { attempt, limits }),
        1 => Just(Step::CheckActiveLeaseCap),
        1 => limits().prop_map(|limits| Step::IncrementActiveLeases { limits }),
        1 => Just(Step::DecrementActiveLeases),
        1 => cost.clone().prop_map(|cpu| Step::CheckPrewarmDispatch { cpu }),
        1 => (cost.clone(), limits()).prop_map(|(cpu, limits)| Step::RecordPrewarmDispatch { cpu, limits }),
        1 => cost.prop_map(|cpu| Step::RecordPrewarmRelease { cpu }),
    ]
}

/// What a step told its caller. Error messages name the backend, so only the kind of error is compared.
#[derive(Debug, PartialEq)]
enum Answer {
    Done,
    Applied(bool),
    Refused(std::mem::Discriminant<LeaseError>),
    Failed,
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

async fn apply(
    store: &dyn QuotaStore,
    tenant: &TenantId,
    step: &Step,
    at: SystemTime,
) -> Result<Answer, TestCaseError> {
    Ok(match step {
        Step::CheckAndReserve { cpu, wall, limits } => {
            admitted(store.check_and_reserve(tenant, *cpu, *wall, limits).await)
        }
        Step::Release { cpu, wall } => recorded(store.release(tenant, *cpu, *wall).await),
        Step::RefundRelease {
            lease,
            cpu,
            wall,
            limits,
        } => {
            let lease = LeaseId::new(format!("lease-{lease}"));
            applied(store.refund_release(tenant, &lease, at, *cpu, *wall, limits).await)
        }
        Step::ReserveAttempt { attempt, limits } => {
            let reservation = reservation(tenant, attempt, at)?;
            admitted(store.reserve_attempt(&reservation, limits).await)
        }
        Step::ReleaseAttempt { attempt, limits } => {
            let reservation = reservation(tenant, attempt, at)?;
            applied(store.release_attempt(&reservation, limits).await)
        }
        Step::CheckActiveLeaseCap => admitted(store.check_active_lease_cap(tenant).await),
        Step::IncrementActiveLeases { limits } => recorded(store.increment_active_leases(tenant, limits).await),
        Step::DecrementActiveLeases => recorded(store.decrement_active_leases(tenant).await),
        Step::CheckPrewarmDispatch { cpu } => admitted(store.check_prewarm_dispatch(tenant, *cpu).await),
        Step::RecordPrewarmDispatch { cpu, limits } => {
            recorded(store.record_prewarm_dispatch(tenant, *cpu, limits).await)
        }
        Step::RecordPrewarmRelease { cpu } => recorded(store.record_prewarm_release(tenant, *cpu).await),
    })
}

/// Each case starts with empty stores and records are kept per month, so a tenant's first record is what a month
/// rollover looks like to a store. Whichever call creates it, it must hold configured caps, never the built-in ones.
fn has_configured_caps(record: &Option<QuotaRecord>) -> bool {
    record
        .as_ref()
        .is_none_or(|record| CAPS.contains(&(record.cap_cpu_seconds, record.cap_wall_seconds, record.active_lease_cap)))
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
    for (tenant, step) in &steps {
        let from_memory = apply(&memory, &tenants[*tenant], step, at).await?;
        let from_nats = apply(&nats, &tenants[*tenant], step, at).await?;
        prop_assert_eq!(from_memory, from_nats, "answers (memory, nats) to {:?}", step);
        for tenant in &tenants {
            let (from_memory, from_nats) = tokio::try_join!(memory.quota_record(tenant), nats.quota_record(tenant))?;
            prop_assert!(
                has_configured_caps(&from_memory) && has_configured_caps(&from_nats),
                "records (memory, nats) of {} after {:?} lost the configured caps: {:?}, {:?}",
                tenant.as_str(),
                step,
                from_memory,
                from_nats
            );
            prop_assert_eq!(
                comparable(from_memory)?,
                comparable(from_nats)?,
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
