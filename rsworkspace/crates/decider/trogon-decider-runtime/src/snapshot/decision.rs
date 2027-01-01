/// Whether to write a snapshot after an acknowledged append.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotDecision {
    /// Do not take a snapshot for this execution.
    Skip,
    /// Take a snapshot for this execution.
    Take,
}
