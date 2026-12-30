pub use SessionInvalidationAccessError as SessionInvalidationDenied;
pub use SessionInvalidationHealthError as SessionInvalidationUnhealthy;

/// Why a Session invalidation watch cannot authorize leases.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SessionInvalidationHealthError {
    #[error("the Session invalidation watch ended")]
    WatchLost,
    #[error("the Session invalidation watch lost its NATS connection")]
    ConnectionLost,
    #[error("the sealing key invalidation stream incarnation changed")]
    StreamChanged,
    #[error("the sealing key invalidation stream no longer meets its protected profile")]
    Configuration,
}

/// Liveness of one series' invalidation watch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionInvalidationHealth {
    /// Fixed catch-up is still draining historical entries for the series.
    CatchingUp,
    /// Catch-up finished; leases may use the advertised revision.
    Ready,
    /// The watch cannot be trusted until the process restarts with an empty cache.
    Unhealthy(SessionInvalidationUnhealthy),
}

/// Why a lease or grant request is refused by the watch.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SessionInvalidationAccessError {
    #[error("the Session invalidation watch has not finished catch-up")]
    NotReady,
    #[error(transparent)]
    Unhealthy(#[from] SessionInvalidationUnhealthy),
}

/// Authoritative catch-up numbers once the watch is ready.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionInvalidationReady {
    boundary: u64,
    applied: u64,
    health_generation: u64,
}

impl SessionInvalidationReady {
    /// Fixed catch-up boundary for this process. Never rises after Ready.
    pub fn boundary(&self) -> u64 {
        self.boundary
    }

    /// Highest invalidation revision applied for this series, including undecodable values.
    pub fn applied(&self) -> u64 {
        self.applied
    }

    /// Monotone counter of unhealthy transitions observed by this watch.
    ///
    /// Holders that granted under an earlier generation must withdraw even when a
    /// quick resume coalesces the intermediate Unhealthy snapshot away.
    pub fn health_generation(&self) -> u64 {
        self.health_generation
    }

    /// Greater of the fixed boundary and the series watermark, for lease grants.
    pub fn advertised_revision(&self) -> u64 {
        self.boundary.max(self.applied)
    }
}

/// Typed snapshot of one series' invalidation watch. No global mutable state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionInvalidationWatchState {
    health: SessionInvalidationHealth,
    boundary: u64,
    applied: u64,
    health_generation: u64,
}

impl SessionInvalidationWatchState {
    pub(crate) fn catching_up(boundary: u64, applied: u64, health_generation: u64) -> Self {
        Self {
            health: SessionInvalidationHealth::CatchingUp,
            boundary,
            applied,
            health_generation,
        }
    }

    pub(crate) fn ready(boundary: u64, applied: u64, health_generation: u64) -> Self {
        Self {
            health: SessionInvalidationHealth::Ready,
            boundary,
            applied,
            health_generation,
        }
    }

    pub(crate) fn unhealthy(
        reason: SessionInvalidationUnhealthy,
        boundary: u64,
        applied: u64,
        health_generation: u64,
    ) -> Self {
        Self {
            health: SessionInvalidationHealth::Unhealthy(reason),
            boundary,
            applied,
            health_generation,
        }
    }

    pub fn health(&self) -> SessionInvalidationHealth {
        self.health
    }

    pub fn boundary(&self) -> u64 {
        self.boundary
    }

    pub fn applied(&self) -> u64 {
        self.applied
    }

    pub fn health_generation(&self) -> u64 {
        self.health_generation
    }

    /// Denies until catch-up finishes and the watch stays healthy.
    pub fn require_ready(&self) -> Result<SessionInvalidationReady, SessionInvalidationDenied> {
        match self.health {
            SessionInvalidationHealth::Ready => Ok(SessionInvalidationReady {
                boundary: self.boundary,
                applied: self.applied,
                health_generation: self.health_generation,
            }),
            SessionInvalidationHealth::CatchingUp => Err(SessionInvalidationDenied::NotReady),
            SessionInvalidationHealth::Unhealthy(reason) => Err(SessionInvalidationDenied::Unhealthy(reason)),
        }
    }

    pub fn advertised_revision(&self) -> Option<u64> {
        self.require_ready().ok().map(|ready| ready.advertised_revision())
    }
}

impl Default for SessionInvalidationWatchState {
    fn default() -> Self {
        Self::catching_up(0, 0, 0)
    }
}
