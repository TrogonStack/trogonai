//! Lease findings: leases whose vCPU hardware counters spend a budget of CPU-seconds in a
//! proof-of-work shape, read on the host through [`crate::telemetry::LeaseSignals`].
//!
//! Counting CPU-seconds rather than requiring a saturated lease means running at a low duty
//! cycle, or on fewer vCPUs, only delays a finding. Only observation exists: findings are
//! logged and exported as metrics.

pub mod detector;
pub mod finding;
pub(crate) mod finding_ledger;
pub mod lease_enforcement;
pub(crate) mod sample_window;
pub mod shape;
pub mod shape_budget;
pub mod telemetry;
#[cfg(test)]
pub(crate) mod test_readings;

pub use detector::observe_leases;
pub use finding::Finding;
pub use lease_enforcement::{LeaseEnforcement, LeaseEnforcementError};
pub use shape::Shape;
pub use shape_budget::{ShapeBudget, ShapeBudgetError};
pub use telemetry::FindingMetrics;
