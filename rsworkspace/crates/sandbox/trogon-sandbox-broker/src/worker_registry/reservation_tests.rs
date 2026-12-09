use std::collections::HashMap;
use std::time::{Duration, SystemTime};

use proptest::prelude::*;
use trogon_sandbox_contract::{CapabilitySupport, ProviderKind, WorkerDispatchProtocol, WorkerHeartbeat, WorkerId};

use super::tests::hb;
use super::*;

type TestResult = Result<(), TestCaseError>;

/// A heartbeat of targeted Fly worker `worker`, emitted at `emitted_at`.
fn targeted(worker: &str, current: u32, max: u32, emitted_at: SystemTime) -> Result<WorkerHeartbeat, TestCaseError> {
    let mut beat = hb(worker, ProviderKind::Fly, current, max, Duration::ZERO)
        .map_err(|error| TestCaseError::fail(error.to_string()))?;
    beat.supports_lease_epoch = CapabilitySupport::Supported;
    beat.dispatch_protocol = WorkerDispatchProtocol::TargetedV1;
    beat.emitted_at = emitted_at;
    Ok(beat)
}

/// Picks a Fly worker the way the broker does, holding the pick.
async fn pick(
    registry: &InMemoryWorkerRegistry,
    reservations: &WorkerReservations,
) -> Result<(WorkerId, WorkerReservation), TestCaseError> {
    let scope = reservations.begin_pick().await;
    let selection = select_provider_with_constraints(
        registry,
        &[ProviderKind::Fly],
        None,
        None,
        WorkerSelectionConstraints {
            reserved: Some(scope.load()),
            ..Default::default()
        },
    )
    .await
    .map_err(|error| TestCaseError::fail(format!("{error:?}")))?;
    let worker = selection
        .worker_id
        .ok_or_else(|| TestCaseError::fail("a Fly pick names its worker"))?;
    Ok((worker.clone(), scope.reserve(ProviderKind::Fly, worker)))
}

async fn three_idle_workers() -> Result<std::sync::Arc<InMemoryWorkerRegistry>, TestCaseError> {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    for worker in ["worker-a", "worker-b", "worker-c"] {
        registry.inject(targeted(worker, 0, 4, SystemTime::now())?).await;
    }
    Ok(registry)
}

#[tokio::test]
async fn a_dropped_pick_frees_its_worker_at_once() -> TestResult {
    let registry = three_idle_workers().await?;
    let reservations = WorkerReservations::new(Duration::from_secs(600));
    let (first, reservation) = pick(&registry, &reservations).await?;
    drop(reservation);
    let (second, _held) = pick(&registry, &reservations).await?;
    assert_eq!(
        first, second,
        "a refused or abandoned dispatch leaves the worker as idle as before"
    );
    Ok(())
}

#[tokio::test]
async fn a_settled_pick_counts_until_a_second_newer_heartbeat() -> TestResult {
    let seen = SystemTime::now();
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    registry.inject(targeted("worker-a", 0, 2, seen)?).await;
    registry.inject(targeted("worker-b", 1, 2, seen)?).await;
    let reservations = WorkerReservations::new(Duration::from_secs(600));
    let (first, reservation) = pick(&registry, &reservations).await?;
    assert_eq!(first.as_str(), "worker-a");
    reservation.settle(Some(seen));

    // The heartbeat the broker held when the dispatch settled predates the
    // lease, so worker-a still counts the pick: 1 of 2, tied with worker-b.
    let scope = reservations.begin_pick().await;
    assert_eq!(scope.load().uncounted(&targeted("worker-a", 0, 2, seen)?), 1);
    drop(scope);

    // The first newer heartbeat may have left the worker before the lease
    // launched and arrived after the reply, so it still counts the pick, even
    // when a picker looks at it more than once.
    let next = targeted("worker-a", 0, 2, seen + Duration::from_secs(1))?;
    let scope = reservations.begin_pick().await;
    assert_eq!(scope.load().uncounted(&next), 1);
    assert_eq!(scope.load().uncounted(&next), 1);
    drop(scope);

    // A heartbeat emitted after that one reports the lease itself.
    let after = targeted("worker-a", 1, 2, seen + Duration::from_secs(2))?;
    let scope = reservations.begin_pick().await;
    assert_eq!(scope.load().uncounted(&after), 0);
    assert_eq!(scope.load().uncounted(&next), 0, "the ended pick is gone");
    Ok(())
}

#[tokio::test]
async fn a_pick_settled_without_a_heartbeat_waits_for_two_new_ones() -> TestResult {
    let reservations = WorkerReservations::new(Duration::from_secs(600));
    let registry = three_idle_workers().await?;
    let (worker, reservation) = pick(&registry, &reservations).await?;
    reservation.settle(None);
    let (worker, now) = (worker.as_str(), SystemTime::now());
    let scope = reservations.begin_pick().await;
    assert_eq!(scope.load().uncounted(&targeted(worker, 0, 4, now)?), 1);
    let later = now + Duration::from_secs(1);
    assert_eq!(scope.load().uncounted(&targeted(worker, 1, 4, later)?), 0);
    Ok(())
}

#[tokio::test]
async fn a_pick_in_flight_counts_past_the_hold() -> TestResult {
    let registry = three_idle_workers().await?;
    let reservations = WorkerReservations::new(Duration::ZERO);
    let (first, _in_flight) = pick(&registry, &reservations).await?;
    tokio::time::sleep(Duration::from_millis(5)).await;
    let (second, _held) = pick(&registry, &reservations).await?;
    assert_ne!(first, second, "the hold starts when the dispatch settles");
    Ok(())
}

#[tokio::test]
async fn a_settled_pick_ages_out_after_the_hold() -> TestResult {
    let registry = three_idle_workers().await?;
    let reservations = WorkerReservations::new(Duration::ZERO);
    let (first, held) = pick(&registry, &reservations).await?;
    held.settle(None);
    tokio::time::sleep(Duration::from_millis(5)).await;
    let (second, _held) = pick(&registry, &reservations).await?;
    assert_eq!(first, second, "a settled pick older than the hold no longer counts");
    Ok(())
}

#[derive(Debug, Clone)]
enum Step {
    Pick,
    /// Drops the held pick at this index, modulo how many are held.
    Drop(usize),
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    prop::collection::vec(
        prop_oneof![3 => Just(Step::Pick), 1 => any::<usize>().prop_map(Step::Drop)],
        1..24,
    )
}

fn workers() -> impl Strategy<Value = Vec<(u32, u32)>> {
    prop::collection::vec((1u32..6).prop_flat_map(|max| (0..max, Just(max))), 1..5)
}

proptest! {
    /// Every pick lands on a worker whose heartbeat load plus the picks still
    /// held on it is lowest relative to its capacity, so a burst never piles
    /// onto one worker while another has more room.
    #[test]
    fn every_pick_takes_the_least_loaded_worker_counting_held_picks(workers in workers(), steps in steps()) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .map_err(|error| TestCaseError::fail(error.to_string()))?;
        runtime.block_on(async {
            let now = SystemTime::now();
            let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
            let mut beats = HashMap::new();
            for (index, (current, max)) in workers.iter().enumerate() {
                let beat = targeted(&format!("worker-{index}"), *current, *max, now)?;
                beats.insert(beat.worker_id.clone(), beat.clone());
                registry.inject(beat).await;
            }
            let reservations = WorkerReservations::new(Duration::from_secs(600));
            let mut held: Vec<(WorkerId, WorkerReservation)> = Vec::new();
            for step in steps {
                match step {
                    Step::Drop(index) if !held.is_empty() => {
                        let at = index % held.len();
                        held.remove(at);
                    }
                    Step::Drop(_) => {}
                    Step::Pick => {
                        let load = |worker: &WorkerId| {
                            let beat = &beats[worker];
                            let picks = held.iter().filter(|(on, _)| on == worker).count() as u64;
                            (u64::from(beat.capacity.current_leases) + picks, u64::from(beat.capacity.max_concurrent_leases))
                        };
                        let eligible: Vec<_> = beats
                            .values()
                            .filter(|beat| beat.capacity.current_leases < beat.capacity.max_concurrent_leases)
                            .map(|beat| beat.worker_id.clone())
                            .collect();
                        if eligible.is_empty() {
                            continue;
                        }
                        let (worker, reservation) = pick(&registry, &reservations).await?;
                        let (picked, picked_max) = load(&worker);
                        for other in &eligible {
                            let (leases, max) = load(other);
                            prop_assert!(
                                picked * max <= leases * picked_max,
                                "picked {worker:?} at {picked}/{picked_max} over {other:?} at {leases}/{max}"
                            );
                        }
                        held.push((worker, reservation));
                    }
                }
            }
            Ok(())
        })?;
    }
}
