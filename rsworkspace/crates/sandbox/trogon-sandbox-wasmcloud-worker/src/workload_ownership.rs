/// How a host entry proves who placed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkloadOwnership {
    /// By the annotations the workload was applied with. Desktop echoes them back.
    Annotations,
    /// By construction. A washlet keeps no annotations, so the control only ever addresses
    /// workload ids it derived from its own worker id, and anything it can read back is its own.
    ByConstruction,
}
