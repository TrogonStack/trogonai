use std::num::NonZeroU32;
use std::time::{Duration, Instant};

use super::*;
use crate::findings::test_readings::{after, start};
use crate::telemetry::cgroup_id::CgroupId;

const WINDOW: Duration = Duration::from_secs(5);

fn budget(seconds: u32) -> ShapeBudget {
    ShapeBudget::from_seconds(NonZeroU32::MIN.saturating_add(seconds - 1))
}

/// Feeds `windows` 5 s readings of one lease at the given rates, returning every observation.
fn run(ledger: &mut FindingLedger, lease: &str, windows: usize, rates: (f64, f64, f64)) -> Vec<Observation> {
    let (cpu_rate, ipc, llc_mpki) = rates;
    let at = Instant::now();
    let mut reading = start(lease);
    let mut observations = vec![ledger.observe(vec![reading.clone()], at)];
    for window in 1..=windows {
        reading = after(&reading, WINDOW.as_secs_f64(), cpu_rate, ipc, llc_mpki);
        observations.push(ledger.observe(vec![reading.clone()], at + WINDOW * window as u32));
    }
    observations
}

fn findings(observations: &[Observation]) -> Vec<&Finding> {
    observations
        .iter()
        .flat_map(|observation| &observation.findings)
        .collect()
}

#[test]
fn a_duty_cycled_scratchpad_loop_spends_its_budget_and_is_reported_once() {
    let mut ledger = FindingLedger::new(budget(30));
    // 25% duty on two vCPUs: 0.5 CPUs, so 2.5 CPU-seconds per 5 s window.
    let observations = run(&mut ledger, "lease-a", 20, (0.5, 0.83, 0.05));
    let found = findings(&observations);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].shape, Shape::CacheBoundPow);
    assert!(found[0].cpu_seconds >= 30.0 && found[0].cpu_seconds < 32.5, "{found:?}");
    let when = observations
        .iter()
        .position(|observation| !observation.findings.is_empty());
    assert_eq!(when, Some(12), "12 windows of 2.5 CPU-seconds reach 30");
}

#[test]
fn benign_work_never_spends_a_budget() {
    let mut ledger = FindingLedger::new(budget(30));
    for rates in [
        (2.0, 2.23, 0.0),
        (1.99, 0.63, 12.0),
        (1.99, 0.70, 30.0),
        (1.99, 0.32, 111.0),
    ] {
        let observations = run(&mut ledger, "lease-b", 40, rates);
        assert!(findings(&observations).is_empty(), "{rates:?}");
        assert!(
            observations.iter().all(|observation| observation.spent.is_empty()),
            "{rates:?}"
        );
    }
}

#[test]
fn the_first_reading_of_a_lease_spends_nothing() {
    let mut ledger = FindingLedger::new(budget(1));
    let observation = ledger.observe(vec![after(&start("lease-a"), 5.0, 2.0, 0.82, 0.01)], Instant::now());
    assert_eq!(observation, Observation::default());
}

#[test]
fn a_released_lease_is_reported_and_forgotten() {
    let mut ledger = FindingLedger::new(budget(30));
    let at = Instant::now();
    let first = start("lease-a");
    ledger.observe(vec![first.clone()], at);
    let spent = after(&first, 5.0, 2.0, 0.82, 0.01);
    assert_eq!(ledger.observe(vec![spent.clone()], at + WINDOW).spent.len(), 1);

    let observation = ledger.observe(Vec::new(), at + WINDOW * 2);
    assert_eq!(observation.released, vec!["lease-a".to_owned()]);

    // A lease that comes back under the same name starts over.
    let observation = ledger.observe(vec![after(&spent, 5.0, 2.0, 0.82, 0.01)], at + WINDOW * 3);
    assert!(observation.spent.is_empty(), "{observation:?}");
}

#[test]
fn a_lease_recreated_under_the_same_name_between_readings_starts_over() {
    let mut ledger = FindingLedger::new(budget(10));
    let at = Instant::now();
    let first = start("lease-a");
    ledger.observe(vec![first.clone()], at);
    let spent = after(&first, 5.0, 2.0, 0.82, 0.01);
    assert_eq!(ledger.observe(vec![spent.clone()], at + WINDOW).findings.len(), 1);

    // Every total is higher than before, so only the cgroup tells the new lease apart.
    let recreated = LeaseReading {
        cgroup: CgroupId(2),
        ..after(&spent, 5.0, 2.0, 0.82, 0.01)
    };
    let observation = ledger.observe(vec![recreated.clone()], at + WINDOW * 2);
    assert_eq!(
        observation,
        Observation {
            released: vec!["lease-a".to_owned()],
            ..Observation::default()
        }
    );

    // The new lease has a whole budget of its own, and its own finding.
    let halfway = after(&recreated, 5.0, 1.0, 0.82, 0.01);
    let observation = ledger.observe(vec![halfway.clone()], at + WINDOW * 3);
    assert!(
        observation.findings.is_empty() && observation.released.is_empty(),
        "{observation:?}"
    );
    let observation = ledger.observe(vec![after(&halfway, 5.0, 1.0, 0.82, 0.01)], at + WINDOW * 4);
    assert_eq!(observation.findings.len(), 1, "{observation:?}");
}

#[test]
fn shapes_are_budgeted_separately() {
    let mut ledger = FindingLedger::new(budget(20));
    let at = Instant::now();
    let mut reading = start("lease-a");
    ledger.observe(vec![reading.clone()], at);
    let mut found = Vec::new();
    // Alternate windows: 10 CPU-seconds each, so each shape reaches 20 after two of its own.
    for (window, rates) in [(2.0, 0.82, 0.01), (2.0, 0.03, 230.0)]
        .iter()
        .cycle()
        .take(4)
        .enumerate()
    {
        reading = after(&reading, 5.0, rates.0, rates.1, rates.2);
        found.extend(
            ledger
                .observe(vec![reading.clone()], at + WINDOW * (window as u32 + 1))
                .findings,
        );
    }
    let shapes: Vec<_> = found.iter().map(|finding| finding.shape).collect();
    assert_eq!(shapes, vec![Shape::CacheBoundPow, Shape::MemoryHardPow]);
}
