/// Where reconciliation learned which workloads might be left over.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReconcileSource {
    /// The host's own list of the namespace.
    #[default]
    HostList,
    /// The ledger's attempts that were never cleaned up, because the host cannot list (a washlet
    /// has no list). Only workloads this worker placed are found, which is all it may delete.
    Ledger,
}
