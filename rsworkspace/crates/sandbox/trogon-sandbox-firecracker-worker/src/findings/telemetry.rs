use prometheus::{CounterVec, IntCounterVec, Opts, Registry};

use super::finding_ledger::Observation;
use super::shape::Shape;

/// Metrics for lease findings: how much CPU time each lease spent in each proof-of-work
/// shape, and how many findings were raised. They live beside the findings so `telemetry`
/// does not depend on `findings`.
pub struct FindingMetrics {
    shape_seconds: CounterVec,
    findings: IntCounterVec,
}

impl FindingMetrics {
    pub fn register(registry: &Registry) -> prometheus::Result<Self> {
        let shape_seconds = CounterVec::new(
            Opts::new(
                "sandbox_firecracker_lease_shape_cpu_seconds_total",
                "CPU time a lease spent in a proof-of-work counter shape",
            ),
            &[LEASE, SHAPE],
        )?;
        let findings = IntCounterVec::new(
            Opts::new(
                "sandbox_firecracker_lease_findings_total",
                "Leases that spent their whole budget in a proof-of-work counter shape",
            ),
            &[SHAPE],
        )?;
        registry.register(Box::new(shape_seconds.clone()))?;
        registry.register(Box::new(findings.clone()))?;
        Ok(Self {
            shape_seconds,
            findings,
        })
    }

    pub(crate) fn record(&self, observation: &Observation) {
        for (lease, shape, seconds) in &observation.spent {
            self.shape_seconds
                .with_label_values(&[lease.as_str(), shape.label()])
                .inc_by(*seconds);
        }
        for finding in &observation.findings {
            self.findings.with_label_values(&[finding.shape.label()]).inc();
        }
        for lease in &observation.released {
            for shape in Shape::ALL {
                // A shape the lease never entered has no series to remove.
                let _ = self.shape_seconds.remove_label_values(&[lease.as_str(), shape.label()]);
            }
        }
    }
}

#[cfg(test)]
mod tests;

mod constants;
use constants::{LEASE, SHAPE};
