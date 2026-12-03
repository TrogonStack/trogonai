use crate::ReconcileSource;

/// What startup reconciliation did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    /// Where the candidates came from.
    pub source: ReconcileSource,
    /// Workloads that no attempt claimed and that are now confirmed gone.
    pub deleted: Vec<String>,
    /// Workloads whose delete was not confirmed. They hold capacity and are retried.
    pub stuck: Vec<String>,
    /// Workloads a live attempt claims, left for that attempt's cleanup.
    pub kept: usize,
    /// Workloads another worker placed in the namespace, left alone.
    pub foreign: usize,
}
