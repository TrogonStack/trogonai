use trogon_sandbox_contract::{GuestRuntime, GuestTarget};

/// A lease named a guest platform the worker does not run.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
#[error("this worker does not run the requested guest {requested:?}; it advertises {advertised:?}")]
pub struct GuestUnsupportedError {
    requested: GuestTarget,
    advertised: Option<GuestRuntime>,
}

impl GuestUnsupportedError {
    pub(crate) fn new(requested: GuestTarget, advertised: Option<GuestRuntime>) -> Self {
        Self { requested, advertised }
    }

    /// The guest the lease named.
    pub fn requested(&self) -> GuestTarget {
        self.requested
    }

    /// The guest the worker advertises, if it advertises one.
    pub fn advertised(&self) -> Option<GuestRuntime> {
        self.advertised
    }
}
