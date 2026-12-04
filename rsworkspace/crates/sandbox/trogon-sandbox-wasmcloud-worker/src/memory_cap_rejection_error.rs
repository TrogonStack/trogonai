/// A guest memory the cap cannot be applied to.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum MemoryCapRejectionError {
    #[error("guests may instantiate at most one linear memory")]
    MultipleMemories,
    #[error("the guest instantiates a core module or component whose memory use cannot be bounded")]
    UnknownInstance,
    /// The memory is 64-bit, which the cap does not bound.
    #[error("memory64 is not supported")]
    Memory64,
    /// The memory is shared.
    #[error("shared memory is not supported")]
    Shared,
    /// The guest needs more memory at start than the budget allows.
    #[error("memory minimum of {minimum} pages exceeds the budget of {budget} pages")]
    MinimumExceedsBudget { minimum: u64, budget: u64 },
}
