use std::sync::Arc;
use std::time::Instant;

use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use super::finding_ledger::FindingLedger;
use super::shape_budget::ShapeBudget;
use super::telemetry::FindingMetrics;
use crate::telemetry::lease_signals::LeaseSignals;

/// Reads every lease's signals on an interval and reports leases that spend their budget
/// in a proof-of-work shape, until `cancel` fires. Observation only: nothing is throttled,
/// paused or released.
pub async fn observe_leases(
    signals: Arc<LeaseSignals>,
    budget: ShapeBudget,
    metrics: FindingMetrics,
    cancel: CancellationToken,
) {
    let mut ledger = FindingLedger::new(budget);
    let mut ticker = tokio::time::interval(SAMPLE_INTERVAL);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = cancel.cancelled() => return,
            _ = ticker.tick() => {}
        }
        let reader = Arc::clone(&signals);
        // A failed read is skipped rather than observed as no leases, which would forget
        // every lease's spent time.
        let readings = match tokio::task::spawn_blocking(move || reader.read()).await {
            Ok(Ok(readings)) => readings,
            Ok(Err(error)) => {
                debug!(%error, "listing lease cgroups failed");
                continue;
            }
            Err(error) => {
                debug!(%error, "reading lease signals failed");
                continue;
            }
        };
        let observation = ledger.observe(readings, Instant::now());
        metrics.record(&observation);
        for finding in &observation.findings {
            warn!(
                lease = %finding.lease,
                shape = finding.shape.label(),
                cpu_seconds = finding.cpu_seconds,
                budget_seconds = budget.seconds(),
                "lease spent its budget in a proof-of-work counter shape"
            );
        }
    }
}

mod constants;
use constants::SAMPLE_INTERVAL;
