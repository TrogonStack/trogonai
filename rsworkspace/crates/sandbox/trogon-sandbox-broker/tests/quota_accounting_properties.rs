//! Quota accounting under random sequences of charges, refunds and retries.
//!
//! `PROPTEST_CASES` sets the number of sequences. A failure prints the shortest failing sequence: pin it as an
//! ordinary test.

use std::collections::HashMap;
use std::time::SystemTime;

use proptest::prelude::*;
use proptest::test_runner::{Config, TestCaseError};
use trogon_sandbox_broker::quota::{
    AttemptQuotaLimits, AttemptQuotaReservation, InMemoryQuotaStore, PrewarmQuota, QuotaRecord, QuotaStore,
    REFUND_RECEIPT_RETENTION,
};
use trogon_sandbox_contract::{DispatchAttemptId, LeaseAccounting, LeaseError, TenantId};

const CPU_CAP: u32 = 12;
const WALL_CAP: u32 = 16;
const ACTIVE_CAP: u32 = 3;
/// Brings a prewarm attempt's CPU into the range of the fixed prewarm cap.
const PREWARM_CPU_SCALE: u32 = 700;

fn config() -> Config {
    Config {
        failure_persistence: None,
        ..Config::default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    Held,
    Released,
}

#[derive(Debug, Clone)]
struct Attempt {
    id: usize,
    cpu: u32,
    wall: u32,
    accounting: LeaseAccounting,
}

#[derive(Debug, Clone)]
enum AttemptStep {
    Reserve(Attempt),
    Release(Attempt),
}

const ATTEMPTS: usize = 6;

fn attempt(id: usize) -> impl Strategy<Value = Attempt> {
    let accounting = prop_oneof![2 => Just(LeaseAccounting::Tenant), 1 => Just(LeaseAccounting::Prewarm)];
    (1..=5_u32, 1..=8_u32, accounting).prop_map(move |(cpu, wall, accounting)| Attempt {
        id,
        cpu: match accounting {
            LeaseAccounting::Tenant => cpu,
            LeaseAccounting::Prewarm => cpu * PREWARM_CPU_SCALE,
        },
        wall,
        accounting,
    })
}

/// Steps over a few attempts that keep their sizes, so a sequence retries and releases what it reserved. Now and
/// then a step reuses an attempt's id for something else.
fn attempt_steps() -> impl Strategy<Value = Vec<AttemptStep>> {
    let attempts: [_; ATTEMPTS] = std::array::from_fn(attempt);
    attempts.prop_flat_map(|attempts| {
        let usual = (0..ATTEMPTS).prop_map(move |id| attempts[id].clone());
        let reused = (0..ATTEMPTS).prop_flat_map(attempt);
        let step = prop_oneof![
            4 => usual.clone().prop_map(AttemptStep::Reserve),
            3 => usual.prop_map(AttemptStep::Release),
            1 => (reused, any::<bool>()).prop_map(|(attempt, reserve)| {
                if reserve {
                    AttemptStep::Reserve(attempt)
                } else {
                    AttemptStep::Release(attempt)
                }
            }),
        ];
        proptest::collection::vec(step, 1..40)
    })
}

/// What the store should hold: every attempt it accepted, with the sizes it was first seen with.
#[derive(Default)]
struct AttemptModel {
    attempts: HashMap<usize, (AttemptQuotaReservation, Phase)>,
}

impl AttemptModel {
    fn held(&self, accounting: LeaseAccounting) -> impl Iterator<Item = &AttemptQuotaReservation> {
        self.attempts
            .values()
            .filter(move |(reservation, phase)| *phase == Phase::Held && reservation.accounting == accounting)
            .map(|(reservation, _)| reservation)
    }

    fn cpu(&self, accounting: LeaseAccounting) -> u32 {
        self.held(accounting).map(|reservation| reservation.cpu_seconds).sum()
    }

    fn wall(&self, accounting: LeaseAccounting) -> u32 {
        self.held(accounting).map(|reservation| reservation.wall_seconds).sum()
    }

    fn fits(&self, reservation: &AttemptQuotaReservation) -> bool {
        let accounting = reservation.accounting;
        let cpu = self.cpu(accounting) + reservation.cpu_seconds;
        let wall = self.wall(accounting) + reservation.wall_seconds;
        let count = self.held(accounting).count() as u32 + 1;
        match accounting {
            LeaseAccounting::Tenant => cpu <= CPU_CAP && wall <= WALL_CAP && count <= ACTIVE_CAP,
            LeaseAccounting::Prewarm => {
                let caps = PrewarmQuota::default();
                u64::from(cpu) <= caps.cpu_cap && count <= caps.count_cap
            }
        }
    }

    fn check(&self, record: &QuotaRecord) -> Result<(), TestCaseError> {
        prop_assert_eq!(record.cpu_seconds_used, self.cpu(LeaseAccounting::Tenant));
        prop_assert_eq!(record.wall_seconds_used, self.wall(LeaseAccounting::Tenant));
        prop_assert_eq!(
            record.active_leases as usize,
            self.held(LeaseAccounting::Tenant).count()
        );
        prop_assert_eq!(
            record.prewarm.total_cpu_seconds,
            u64::from(self.cpu(LeaseAccounting::Prewarm))
        );
        prop_assert_eq!(
            record.prewarm.active_count as usize,
            self.held(LeaseAccounting::Prewarm).count()
        );
        Ok(())
    }
}

async fn attempts_hold(steps: Vec<AttemptStep>) -> Result<(), TestCaseError> {
    let tenant = TenantId::new("tenant")?;
    let created_at = SystemTime::now();
    let limits = AttemptQuotaLimits {
        cpu: CPU_CAP,
        wall: WALL_CAP,
        active: ACTIVE_CAP,
        max_lease_lifetime_seconds: 3_600,
    };
    let store = InMemoryQuotaStore::new();
    let mut model = AttemptModel::default();
    for step in &steps {
        let (AttemptStep::Reserve(attempt) | AttemptStep::Release(attempt)) = step;
        let reservation = AttemptQuotaReservation {
            tenant: tenant.clone(),
            attempt_id: DispatchAttemptId::new(format!("attempt-{}", attempt.id))?,
            created_at,
            cpu_seconds: attempt.cpu,
            wall_seconds: attempt.wall,
            accounting: attempt.accounting,
        };
        let known = model.attempts.get(&attempt.id).cloned();
        match step {
            AttemptStep::Reserve(_) => {
                let outcome = store.reserve_attempt(&reservation, &limits).await;
                match known {
                    Some((first, Phase::Held)) if first == reservation => {
                        prop_assert!(outcome.is_ok(), "a retried reservation was refused");
                    }
                    Some(_) => prop_assert!(outcome.is_err(), "a released or reused attempt was reserved"),
                    None if model.fits(&reservation) => {
                        prop_assert!(outcome.is_ok(), "a reservation that fits was refused: {outcome:?}");
                        model.attempts.insert(attempt.id, (reservation, Phase::Held));
                    }
                    None => prop_assert!(
                        matches!(
                            outcome,
                            Err(LeaseError::QuotaExceeded { .. }
                                | LeaseError::TooManyActiveLeases { .. }
                                | LeaseError::PrewarmQuotaExceeded { .. })
                        ),
                        "a reservation over its cap was not refused for quota: {outcome:?}"
                    ),
                }
            }
            AttemptStep::Release(_) => {
                let outcome = store.release_attempt(&reservation, &limits).await;
                match known {
                    Some((first, _)) if first != reservation => {
                        prop_assert!(outcome.is_err(), "a reused attempt id was released");
                    }
                    known => {
                        let was_held = matches!(known, Some((_, Phase::Held)));
                        prop_assert_eq!(
                            outcome?,
                            was_held,
                            "only the first release of a held attempt refunds it"
                        );
                        model.attempts.insert(attempt.id, (reservation, Phase::Released));
                    }
                }
            }
        }
        let record = store.quota_record(&tenant).await?;
        model.check(&record.unwrap_or_else(|| QuotaRecord::new(CPU_CAP, WALL_CAP)))?;
    }
    Ok(())
}

#[derive(Debug, Clone)]
enum RefundStep {
    Charge { lease: usize },
    Refund { lease: usize },
    Advance { seconds: u64 },
}

const LEASES: usize = 5;

fn refund_step(advance: std::ops::RangeInclusive<u64>) -> impl Strategy<Value = RefundStep> {
    prop_oneof![
        2 => (0..LEASES).prop_map(|lease| RefundStep::Charge { lease }),
        3 => (0..LEASES).prop_map(|lease| RefundStep::Refund { lease }),
        1 => advance.prop_map(|seconds| RefundStep::Advance { seconds }),
    ]
}

/// Every lease costs something different, so a refund credited to the wrong lease changes the totals.
fn cost(lease: usize) -> (u32, u32) {
    let size = lease as u32 + 1;
    (size, 2 * size)
}

fn refunds_return_what_was_charged(steps: &[RefundStep]) -> Result<(), TestCaseError> {
    let mut record = QuotaRecord::new(CPU_CAP, WALL_CAP);
    let mut live = [None::<bool>; LEASES];
    let mut now = 1_000_u64;
    for step in steps {
        match step {
            RefundStep::Charge { lease } if live[*lease].is_none() => {
                let (cpu, wall) = cost(*lease);
                if !record.would_exceed(cpu, wall) {
                    record.consume(cpu, wall);
                    record.increment_active_leases();
                    live[*lease] = Some(true);
                }
            }
            RefundStep::Refund { lease } => {
                if let Some(held) = live[*lease] {
                    let (cpu, wall) = cost(*lease);
                    let applied = record.refund_release_once(&format!("lease-{lease}"), now, cpu, wall);
                    prop_assert_eq!(applied, held, "a lease is refunded once");
                    live[*lease] = Some(false);
                }
            }
            RefundStep::Charge { .. } => {}
            RefundStep::Advance { seconds } => now += seconds,
        }
        let held = (0..LEASES).filter(|lease| live[*lease] == Some(true));
        let (cpu, wall) = held
            .clone()
            .map(cost)
            .fold((0, 0), |total, cost| (total.0 + cost.0, total.1 + cost.1));
        prop_assert_eq!((record.cpu_seconds_used, record.wall_seconds_used), (cpu, wall));
        prop_assert_eq!(record.active_leases as usize, held.count());
        prop_assert!(record.cpu_seconds_used <= CPU_CAP && record.wall_seconds_used <= WALL_CAP);
    }
    Ok(())
}

/// Ages up to the retention, with the last second a receipt counts and the first it does not drawn often.
fn receipt_age() -> impl Strategy<Value = u64> {
    let keep = REFUND_RECEIPT_RETENTION.as_secs();
    prop_oneof![0..=keep, Just(0), Just(keep - 1), Just(keep)]
}

/// Each step lets some time pass and then refunds a lease.
fn receipts_last_for_the_retention(steps: &[(u64, usize)]) -> Result<(), TestCaseError> {
    let keep = REFUND_RECEIPT_RETENTION.as_secs();
    let mut record = QuotaRecord::new(CPU_CAP, WALL_CAP);
    let mut refunded_at = HashMap::new();
    let mut now = 1_000_u64;
    for (seconds, lease) in steps {
        now += seconds;
        let expected = refunded_at.get(lease).is_none_or(|at| now - at >= keep);
        let applied = record.refund_release_once(&format!("lease-{lease}"), now, 0, 0);
        prop_assert_eq!(applied, expected);
        if applied {
            refunded_at.insert(*lease, now);
        }
    }
    Ok(())
}

const REFUND_STEPS: std::ops::Range<usize> = 1..40;

proptest! {
    #![proptest_config(config())]

    #[test]
    fn attempts_are_charged_and_refunded_exactly_once(steps in attempt_steps()) {
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        runtime.block_on(attempts_hold(steps))?;
    }

    #[test]
    fn a_lease_is_refunded_once_while_its_receipt_lasts(
        steps in proptest::collection::vec(
            refund_step(0..=REFUND_RECEIPT_RETENTION.as_secs() / REFUND_STEPS.end as u64),
            REFUND_STEPS,
        ),
    ) {
        refunds_return_what_was_charged(&steps)?;
    }

    #[test]
    fn a_refund_receipt_lasts_for_the_retention(
        steps in proptest::collection::vec(
            (receipt_age(), 0..LEASES),
            REFUND_STEPS,
        ),
    ) {
        receipts_last_for_the_retention(&steps)?;
    }
}
