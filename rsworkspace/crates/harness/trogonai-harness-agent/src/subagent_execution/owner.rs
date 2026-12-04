//! The owner that supervises a session's live children.

use trogonai_harness_session::store::SessionStore;
use trogonai_harness_subagent::execution::notification::{NotificationPoller, NotificationSchedules};
use trogonai_harness_subagent::execution::waiter::ChildWaiters;
use trogonai_harness_subagent::manager::Manager;

use crate::subagent_execution::services::Services;

mod completion;
mod constants;
mod durable;
#[cfg(test)]
mod fixture;
mod join;
mod lifecycle;
mod notification;
pub mod persistence;
mod reaper;
mod recovery;
mod run;
mod slot;
mod waiter;

pub use completion::{COMPLETION_CAPACITY, Completion, CompletionCache, OneResult};
pub use durable::{CloseError, ControlAccess};
pub use reaper::ReaperPause;
pub use recovery::{ExternalBusySet, MAX_RECOVERY_SNAPSHOT_RESTARTS, ResumeAccess, find_delivery_by_id, has_pending};
pub use slot::{Slot, SlotFinalizer};

/// The owner is shutting down and admits no more work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("the owner is closed")]
pub struct OwnerClosedError;

/// Supervises every child of one session that is live right now.
pub struct Owner<'a> {
    persistence: std::rc::Rc<dyn persistence::OrdinaryExecutionPersistence + 'a>,
    manager: &'a Manager<'a>,
    services: &'a dyn Services,
    notification_poller: Option<&'a dyn NotificationPoller>,
    closed: bool,
    started_any: bool,
    notification_schedules: NotificationSchedules,
    child_waiters: ChildWaiters,
    slots: Vec<Slot>,
    completions: CompletionCache,
    recovery_external_busy: ExternalBusySet,
}

impl<'a> Owner<'a> {
    /// An owner over a session with nothing live in it yet.
    ///
    /// `sessions`, `manager` and `services` are borrowed fresh from the
    /// caller; everything else starts empty, matching a `Runtime` that has
    /// not started or recovered any child.
    #[must_use]
    pub fn new(
        sessions: &'a SessionStore,
        manager: &'a Manager<'a>,
        services: &'a dyn Services,
        notification_poller: Option<&'a dyn NotificationPoller>,
    ) -> Self {
        Self::with_persistence(
            std::rc::Rc::new(persistence::NativeOrdinaryExecutionPersistence::new(sessions)),
            manager,
            services,
            notification_poller,
        )
    }

    /// Build an owner from one canonical ordinary execution backend.
    #[must_use]
    pub fn with_persistence(
        persistence: std::rc::Rc<dyn persistence::OrdinaryExecutionPersistence + 'a>,
        manager: &'a Manager<'a>,
        services: &'a dyn Services,
        notification_poller: Option<&'a dyn NotificationPoller>,
    ) -> Self {
        Self {
            persistence,
            manager,
            services,
            notification_poller,
            closed: false,
            started_any: false,
            notification_schedules: NotificationSchedules::default(),
            child_waiters: ChildWaiters::default(),
            slots: Vec::new(),
            completions: CompletionCache::new(),
            recovery_external_busy: ExternalBusySet::new(),
        }
    }

    /// The canonical ordinary execution issuer.
    #[must_use]
    pub fn persistence(&self) -> &dyn persistence::OrdinaryExecutionPersistence {
        self.persistence.as_ref()
    }

    /// Whether this owner has stopped admitting new work.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Whether any child was ever put to work here.
    ///
    /// It answers the one question a host-exit recovery pass needs on the way down: an owner
    /// that never started a child has nothing to recover, so the pass can be skipped outright.
    /// It is deliberately sticky and is never cleared, not even by [`Owner::shutdown`], because
    /// "did this owner ever run anything" stays true after the last slot is gone.
    #[must_use]
    pub fn started_any(&self) -> bool {
        self.started_any
    }
}
