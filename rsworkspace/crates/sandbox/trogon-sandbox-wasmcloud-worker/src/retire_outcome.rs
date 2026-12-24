/// What retiring a lease's run found.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum RetireOutcome {
    /// The run named by the request is not the one held, or none is.
    Stale,
    /// The run was held and has now been stopped.
    Purged,
    /// The run had already finished, or never started.
    Settled,
}
