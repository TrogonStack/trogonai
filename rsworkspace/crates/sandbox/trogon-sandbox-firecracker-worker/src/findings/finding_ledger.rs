use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Instant;

use super::finding::Finding;
use super::sample_window::SampleWindow;
use super::shape::Shape;
use super::shape_budget::ShapeBudget;
use crate::telemetry::lease_signals::LeaseReading;

/// Accumulates, per lease and shape, the CPU-seconds spent in a proof-of-work shape, and
/// yields one [`Finding`] per lease and shape once that total reaches the budget.
pub(crate) struct FindingLedger {
    budget: ShapeBudget,
    leases: HashMap<String, LeaseLedger>,
}

#[derive(Default)]
struct LeaseLedger {
    last: Option<(LeaseReading, Instant)>,
    spent: BTreeMap<Shape, f64>,
    reported: BTreeSet<Shape>,
}

/// What one round of readings changed.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Observation {
    /// CPU-seconds added to a lease's total in a shape this round.
    pub(crate) spent: Vec<(String, Shape, f64)>,
    pub(crate) findings: Vec<Finding>,
    /// Leases seen before whose cgroup is gone, even if another now has the same name.
    pub(crate) released: Vec<String>,
}

impl FindingLedger {
    pub(crate) fn new(budget: ShapeBudget) -> Self {
        Self {
            budget,
            leases: HashMap::new(),
        }
    }

    /// Takes one reading of every current lease, taken at `at`.
    pub(crate) fn observe(&mut self, readings: Vec<LeaseReading>, at: Instant) -> Observation {
        let mut observation = Observation::default();
        let current: HashMap<_, _> = readings
            .iter()
            .map(|reading| (reading.lease.as_str(), reading.cgroup))
            .collect();
        self.leases.retain(|lease, ledger| {
            let keep = ledger
                .last
                .as_ref()
                .is_some_and(|(last, _)| current.get(lease.as_str()) == Some(&last.cgroup));
            if !keep {
                observation.released.push(lease.clone());
            }
            keep
        });
        observation.released.sort();
        for reading in readings {
            let ledger = self.leases.entry(reading.lease.clone()).or_default();
            let window = ledger.last.as_ref().and_then(|(before, when)| {
                SampleWindow::between(before, &reading, at.saturating_duration_since(*when))
            });
            if let Some((window, shape)) = window.and_then(|window| window.shape().map(|shape| (window, shape))) {
                let spent = ledger.spent.entry(shape).or_default();
                *spent += window.cpu_seconds;
                observation
                    .spent
                    .push((reading.lease.clone(), shape, window.cpu_seconds));
                if *spent >= self.budget.seconds() && ledger.reported.insert(shape) {
                    observation.findings.push(Finding {
                        lease: reading.lease.clone(),
                        shape,
                        cpu_seconds: *spent,
                    });
                }
            }
            ledger.last = Some((reading, at));
        }
        observation
    }
}

#[cfg(test)]
mod tests;
