//! One managed child's cooperative run slot.

use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::Waker;

use trogonai_harness_host::CancelToken;
use trogonai_harness_types::SessionId;

use crate::approval_registry::ApprovalWaiter;
use crate::execution::waiter::ChildWaiter;
use crate::live_metrics::LiveMetrics;
use crate::tool_host::managed::ManagedObservation;

use super::feedback::ActiveSteering;

/// Whether a slot's run has been published to durable state yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotCompletion {
    /// The turn is still in flight.
    Running,
    /// The outcome was written to the registry.
    Published(ManagedObservation),
    /// [`finish`](super::finish) could not file the outcome.
    Unpublished,
}

/// Who is waiting for a pinned worker route to be released.
#[derive(Debug, Default)]
pub(crate) struct RouteGate {
    /// How many callers hold the route open.
    pub refs: usize,
    /// Tasks waiting for the pin count to reach zero.
    waiters: Vec<Waker>,
}

impl RouteGate {
    /// Increments the pin count when a worker is attached.
    #[must_use]
    pub fn pin(&mut self, worker_attached: bool) -> bool {
        if !worker_attached {
            return false;
        }
        self.refs = self.refs.saturating_add(1);
        true
    }

    /// Decrements the pin count and wakes anyone waiting for zero.
    pub fn release(&mut self) {
        debug_assert!(self.refs > 0, "route release without a matching pin");
        self.refs = self.refs.saturating_sub(1);
        if self.refs == 0 {
            let waiters = std::mem::take(&mut self.waiters);
            for waker in waiters {
                waker.wake();
            }
        }
    }

    /// Whether nobody holds the route pinned, registering `waker` if somebody does.
    ///
    /// Checked under the owner lock each time, so a waiter never holds that
    /// lock across the wait itself.
    pub fn unpinned_or_watched(&mut self, waker: &Waker) -> bool {
        if self.refs == 0 {
            return true;
        }
        if !self.waiters.iter().any(|existing| existing.will_wake(waker)) {
            self.waiters.push(waker.clone());
        }
        false
    }
}

/// The live half of one managed child run.
#[derive(Debug)]
pub struct SlotState {
    /// Whose run this is.
    pub child_id: SessionId,
    /// Whether somebody asked this run to stop.
    pub cancel: CancelToken,
    /// Whether the owner is shutting down around this run.
    pub shutdown: bool,
    /// The turn blocked on an approval, when one is in flight.
    pub worker: Option<Rc<dyn ApprovalWaiter>>,
    /// The worker that accepts active steering, when one is attached.
    pub active_steering: Option<Rc<dyn ActiveSteering>>,
    /// Which unit of work the slot is running, when known.
    pub work_id: Option<String>,
    /// How many callers are blocked in [`Owner::wait`](super::Owner::wait).
    pub waiters: usize,
    /// Pins held against [`SlotState::worker`] being cleared.
    pub(crate) route: RouteGate,
    /// Whether the outcome reached durable state.
    pub completion: SlotCompletion,
    pub(crate) publication_admitted: bool,
    pub(crate) expected_work: Option<trogonai_harness_types::WorkId>,
    /// Who to tell when [`SlotState::completion`] leaves [`SlotCompletion::Running`].
    pub done: ChildWaiter,
    /// Live input-token metrics for this child run.
    pub metrics: LiveMetrics,
}

impl SlotState {
    /// A fresh slot for one child, not yet running to completion.
    #[must_use]
    pub fn new(child_id: SessionId) -> Self {
        Self {
            done: ChildWaiter::for_child(child_id.clone()),
            child_id,
            cancel: CancelToken::new(),
            shutdown: false,
            worker: None,
            active_steering: None,
            work_id: None,
            waiters: 0,
            route: RouteGate::default(),
            completion: SlotCompletion::Running,
            publication_admitted: false,
            expected_work: None,
            metrics: LiveMetrics::default(),
        }
    }
}

/// Shared owner state a route waiter reaches back into.
#[derive(Debug)]
pub struct OwnerSlots {
    pub(crate) slots: Vec<SlotState>,
    pub(crate) feedback: Vec<super::feedback::FeedbackEntry>,
    pub(crate) closed: bool,
    /// Starts parked until a finished slot's last waiter lets go.
    pub(crate) waiters_released: Vec<Waker>,
}

/// The owner's slots, which only a panic while holding them could lose.
#[expect(
    clippy::expect_used,
    reason = "a poisoned lock means another thread already panicked mid-update"
)]
pub(super) fn lock_slots(slots: &Mutex<OwnerSlots>) -> MutexGuard<'_, OwnerSlots> {
    slots.lock().expect("nothing panics holding managed-owner slots")
}

/// Handle other subsystems use to reach one slot under the owner lock.
pub(crate) struct SlotAccess<'a> {
    pub slots: &'a mut Vec<SlotState>,
}

impl<'a> SlotAccess<'a> {
    /// Finds one slot by child id.
    #[must_use]
    #[expect(
        dead_code,
        reason = "slot lookup through the access adapter awaits managed-owner wiring"
    )]
    pub fn find_mut(&mut self, child_id: &SessionId) -> Option<&mut SlotState> {
        self.slots.iter_mut().find(|slot| &slot.child_id == child_id)
    }
}

/// The waiter registered with [`crate::approval_registry::Registry`] for one slot.
#[derive(Debug)]
pub struct SlotRouteWaiter {
    owner: Weak<Mutex<OwnerSlots>>,
    child_id: SessionId,
}

impl SlotRouteWaiter {
    /// Builds the route waiter one slot registers with the approval registry.
    #[must_use]
    pub(crate) fn new(owner: Weak<Mutex<OwnerSlots>>, child_id: SessionId) -> Rc<Self> {
        Rc::new(Self { owner, child_id })
    }
}

#[async_trait::async_trait(?Send)]
impl ApprovalWaiter for SlotRouteWaiter {
    async fn submit_response_after_commit(
        &self,
        expected_request_id: u64,
        response: trogonai_harness_permissions::PromptResponse,
        commit: crate::approval_registry::ApprovalCommit<'_>,
    ) -> Result<crate::approval_registry::ResponseSubmission, crate::approval_registry::PersistenceError> {
        let owner = self
            .owner
            .upgrade()
            .ok_or(crate::approval_registry::PersistenceError::CommitFailed)?;
        let worker = lock_slots(&owner)
            .slots
            .iter()
            .find(|slot| slot.child_id == self.child_id)
            .and_then(|slot| slot.worker.clone());
        match worker {
            Some(worker) => {
                worker
                    .submit_response_after_commit(expected_request_id, response, commit)
                    .await
            }
            None => Ok(crate::approval_registry::ResponseSubmission::NoPending),
        }
    }

    fn cancel_approval_turn(&self) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let worker = lock_slots(&owner)
            .slots
            .iter()
            .find(|slot| slot.child_id == self.child_id)
            .and_then(|slot| slot.worker.clone());
        if let Some(worker) = worker {
            worker.cancel_approval_turn();
        }
    }
}

/// A scoped pin on one slot's worker route.
#[derive(Debug)]
pub struct WorkerRoutePin<'owner> {
    owner: &'owner Arc<Mutex<OwnerSlots>>,
    child_id: SessionId,
    held: bool,
}

impl<'owner> WorkerRoutePin<'owner> {
    /// Tries to pin the route for one child.
    ///
    /// Returns `false` when no worker is attached yet.
    #[expect(dead_code, reason = "the route-pin entry point awaits approval routing wiring")]
    pub(crate) fn pin(owner: &'owner Arc<Mutex<OwnerSlots>>, child_id: &SessionId) -> Self {
        let mut guard = lock_slots(owner);
        let held = guard
            .slots
            .iter_mut()
            .find(|slot| &slot.child_id == child_id)
            .is_some_and(|slot| slot.route.pin(slot.worker.is_some()));
        Self {
            owner,
            child_id: child_id.clone(),
            held,
        }
    }
}

impl Drop for WorkerRoutePin<'_> {
    fn drop(&mut self) {
        if self.held {
            let mut guard = lock_slots(self.owner);
            if let Some(slot) = guard.slots.iter_mut().find(|slot| slot.child_id == self.child_id) {
                slot.route.release();
            }
            self.held = false;
        }
    }
}
