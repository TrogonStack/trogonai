//! The cooperative owner loop for managed children.

use std::future::poll_fn;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

use trogonai_harness_host::{CancelToken, Clock, Timer};
use trogonai_harness_tooling::subagent_label::SteeringDelivery;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::hash::ContentHash;

use crate::approval_registry::ApprovalPersistence;
use crate::execution::waiter::ChildWaiter;

use super::feedback::ActiveSteering;
use super::feedback::{FeedbackEntry, FeedbackResult, FeedbackUpdate, MAX_FEEDBACK_ITEMS};
use super::run::{FinishError, OneOutcome, trace_finish_failure};
use super::slot::{OwnerSlots, SlotCompletion, SlotState};
use crate::tool_host::managed::ManagedObservation;

fn completion_is_current(slot: &SlotState, work: &str) -> bool {
    !matches!(slot.completion, SlotCompletion::Published(_))
        && slot
            .expected_work
            .as_ref()
            .is_none_or(|expected| expected.as_str() == work)
}

/// Whether a start request actually started work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartResult {
    /// A slot was created or revived for the child.
    Started,
    /// That child already had a running slot.
    AlreadyRunning,
}

/// Why a managed child could not be started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum StartError {
    /// The owner is shutting down and admits no more children.
    #[error("the owner is closed")]
    OwnerClosed,
    /// The child's run could not be started.
    ///
    /// Cooperative slots never spawn OS threads, so nothing in this crate returns it.
    #[error("that child could not be started")]
    ThreadSpawnFailed,
}

/// Why waiting on a managed child failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WaitError {
    /// The child is not in the registry.
    #[error("child unavailable")]
    ChildUnavailable,
    /// The persisted registry could not be read.
    #[error("state unavailable")]
    StateUnavailable,
}

/// Why cancelling a managed child failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum CancelError {
    /// No running slot matched the child.
    #[error("child unavailable")]
    ChildUnavailable,
    /// The outcome has entered its serialized durable publication.
    #[error("completion already settling")]
    AlreadySettling,
}

/// Whether a stop request changed an active child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelOutcome {
    /// The active child was asked to stop before completion admission.
    Requested,
    /// The published terminal outcome already records explicit cancellation.
    AlreadyCancelled,
    /// This child had already reached a terminal live state.
    AlreadySettled,
}

/// What a managed supervisor saw when a child was read from durable state.
pub type Observation = ManagedObservation;

/// Runs managed children for one parent session.
#[derive(Debug)]
pub struct Owner<P> {
    slots: Arc<Mutex<OwnerSlots>>,
    pub(crate) approvals: crate::approval_registry::Registry<P>,
    max_history_turns: usize,
    tracer: Arc<trogonai_harness_host::trace::Tracer>,
    parent_cancel: Option<CancelToken>,
}

impl<P: ApprovalPersistence> Owner<P> {
    /// An owner with an empty slot list and a fresh approval registry.
    #[must_use]
    // Managed ownership is confined to the single-threaded cooperative runtime.
    #[allow(clippy::arc_with_non_send_sync)]
    pub fn new(approvals: crate::approval_registry::Registry<P>) -> Self {
        Self {
            slots: Arc::new(Mutex::new(OwnerSlots {
                slots: Vec::new(),
                feedback: Vec::new(),
                closed: false,
                waiters_released: Vec::new(),
            })),
            approvals,
            max_history_turns: 8,
            tracer: Arc::new(trogonai_harness_host::trace::Tracer::disabled()),
            parent_cancel: None,
        }
    }

    /// Installs the diagnostic destination for bounded state publication failures.
    #[must_use]
    pub fn with_tracer(mut self, tracer: Arc<trogonai_harness_host::trace::Tracer>) -> Self {
        self.tracer = tracer;
        self
    }

    /// Binds completion admission to the enclosing operation's current stop token.
    #[must_use]
    pub fn with_parent_cancel(mut self, cancel: CancelToken) -> Self {
        self.parent_cancel = Some(cancel);
        self
    }

    /// Attaches the concrete approval worker for the active work generation.
    pub fn attach_active_worker(
        &self,
        child_id: &SessionId,
        work_id: &str,
        worker: std::rc::Rc<dyn crate::approval_registry::ApprovalWaiter>,
    ) -> bool {
        let mut guard = self.slots.lock().expect("managed owner slots");
        let Some(slot) = guard.slots.iter_mut().find(|slot| {
            &slot.child_id == child_id
                && slot.work_id.as_deref() == Some(work_id)
                && slot.completion == SlotCompletion::Running
                && !slot.publication_admitted
                && !slot.cancel.is_cancelled()
        }) else {
            return false;
        };
        slot.worker = Some(worker);
        true
    }

    /// The shared slot state the cooperative driver and route waiters reach.
    #[must_use]
    pub fn slots(&self) -> Arc<Mutex<OwnerSlots>> {
        Arc::clone(&self.slots)
    }

    /// The approval registry outstanding routes write through.
    #[must_use]
    pub fn approvals(&self) -> &crate::approval_registry::Registry<P> {
        &self.approvals
    }

    /// How many history turns one managed child turn may read.
    #[must_use]
    pub const fn max_history_turns(&self) -> usize {
        self.max_history_turns
    }

    /// Whether one child still has a running slot.
    #[must_use]
    pub fn has_running_child(&self, child_id: &SessionId) -> bool {
        let guard = self.slots.lock().expect("nothing panics holding managed-owner slots");
        guard
            .slots
            .iter()
            .any(|slot| &slot.child_id == child_id && slot.completion == SlotCompletion::Running)
    }

    /// Attaches the active worker route that accepts feedback for one work
    /// generation.
    ///
    /// Returns `false` when the child has no running slot. Keeping this update
    /// under the owner lock makes the work id and route become visible
    /// together, which is what [`Self::steer`] relies on.
    pub fn attach_active_steering(
        &self,
        child_id: &SessionId,
        work_id: &str,
        steering: std::rc::Rc<dyn ActiveSteering>,
    ) -> bool {
        let mut guard = self.slots.lock().expect("nothing panics holding managed-owner slots");
        let Some(slot) = guard
            .slots
            .iter_mut()
            .find(|slot| &slot.child_id == child_id && slot.completion == SlotCompletion::Running)
        else {
            return false;
        };
        slot.work_id = Some(work_id.to_owned());
        slot.active_steering = Some(steering);
        true
    }

    /// Creates or revives the slot for one child.
    ///
    /// The cooperative driver must run [`super::run::run_one`] after this returns
    /// [`StartResult::Started`].
    ///
    /// Those waiters run on this same thread, so here the start yields until the last of them
    /// lets go instead.
    ///
    /// # Errors
    ///
    /// [`StartError::OwnerClosed`] once [`Owner::close`] has run.
    pub async fn start(&self, child_id: SessionId) -> Result<StartResult, StartError> {
        self.start_bound(child_id, None).await
    }

    /// Starts one admitted work generation, retaining its identity across failed reads.
    pub async fn start_work(
        &self,
        child_id: SessionId,
        work: trogonai_harness_types::WorkId,
    ) -> Result<StartResult, StartError> {
        self.start_bound(child_id, Some(work)).await
    }

    pub(crate) fn expected_work(&self, child_id: &SessionId) -> Option<trogonai_harness_types::WorkId> {
        self.slots
            .lock()
            .expect("managed owner slots")
            .slots
            .iter()
            .find(|slot| &slot.child_id == child_id)
            .and_then(|slot| slot.expected_work.clone())
    }

    async fn start_bound(
        &self,
        child_id: SessionId,
        work: Option<trogonai_harness_types::WorkId>,
    ) -> Result<StartResult, StartError> {
        poll_fn(|context| {
            let mut guard = self.slots.lock().expect("nothing panics holding managed-owner slots");
            if guard.closed {
                return Poll::Ready(Err(StartError::OwnerClosed));
            }
            let Some(index) = guard.slots.iter().position(|slot| slot.child_id == child_id) else {
                let mut slot = SlotState::new(child_id.clone());
                slot.expected_work = work.clone();
                guard.slots.push(slot);
                return Poll::Ready(Ok(StartResult::Started));
            };
            if guard.slots[index].completion == SlotCompletion::Running {
                return Poll::Ready(Ok(StartResult::AlreadyRunning));
            }
            if guard.slots[index].waiters != 0 {
                let waker = context.waker();
                if !guard.waiters_released.iter().any(|existing| existing.will_wake(waker)) {
                    guard.waiters_released.push(waker.clone());
                }
                return Poll::Pending;
            }
            purge_acknowledged_feedback(&mut guard.feedback, &child_id);
            let finished = guard.slots.swap_remove(index);
            let mut slot = SlotState::new(child_id.clone());
            slot.expected_work = work.clone();
            guard.slots.push(slot);
            drop(guard);
            destroy_slot(finished);
            Poll::Ready(Ok(StartResult::Started))
        })
        .await
    }

    /// Replays a queued feedback receipt when the operation id matches.
    #[must_use]
    pub fn feedback_replay(&self, operation_id: &str, fingerprint: ContentHash) -> Option<FeedbackResult> {
        let guard = self.slots.lock().expect("nothing panics holding managed-owner slots");
        feedback_replay_locked(&guard.feedback, operation_id, fingerprint)
    }

    /// Queues feedback for one running child.
    #[allow(clippy::too_many_arguments)]
    pub async fn steer(
        &self,
        store: &mut dyn crate::scheduler_persistence::ManagedRecords,
        child_id: &SessionId,
        work_id: &str,
        operation_id: &str,
        fingerprint: ContentHash,
        text: &str,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
    ) -> FeedbackResult {
        if let Some(settled) = self.steer_live_slot(child_id, work_id, operation_id, fingerprint, text) {
            return settled;
        }
        let observation = match super::observe(store, child_id, clock, timer, cancel).await {
            Ok(observation) => observation,
            Err(_) => return FeedbackResult::Unavailable,
        };
        if matches!(
            observation.phase,
            crate::child_state::Phase::Running | crate::child_state::Phase::AwaitingApproval
        ) {
            FeedbackResult::Unavailable
        } else {
            FeedbackResult::Waiting
        }
    }

    /// Settles feedback against the child's live slot, or `None` when it has none.
    fn steer_live_slot(
        &self,
        child_id: &SessionId,
        work_id: &str,
        operation_id: &str,
        fingerprint: ContentHash,
        text: &str,
    ) -> Option<FeedbackResult> {
        let mut guard = self.slots.lock().expect("nothing panics holding managed-owner slots");
        if guard.closed {
            return Some(FeedbackResult::Unavailable);
        }
        if let Some(replay) = feedback_replay_locked(&guard.feedback, operation_id, fingerprint) {
            return Some(replay);
        }
        let slot = guard
            .slots
            .iter()
            .find(|slot| slot.child_id.as_str() == child_id.as_str())?;
        if slot.cancel.is_cancelled() || slot.shutdown {
            return Some(FeedbackResult::Cancelled);
        }
        if !matches!(slot.completion, SlotCompletion::Running) {
            return Some(if matches!(slot.completion, SlotCompletion::Published(_)) {
                FeedbackResult::Waiting
            } else {
                FeedbackResult::Unavailable
            });
        }
        let Some(active_work_id) = slot.work_id.as_deref() else {
            return Some(FeedbackResult::Waiting);
        };
        if active_work_id != work_id {
            return Some(FeedbackResult::Waiting);
        }
        let Some(steering) = slot.active_steering.clone() else {
            return Some(FeedbackResult::Waiting);
        };
        if guard.feedback.len() >= MAX_FEEDBACK_ITEMS {
            return Some(FeedbackResult::Capacity);
        }
        let entry = FeedbackEntry::new(child_id.clone(), operation_id.to_owned(), fingerprint);
        let receipt = &entry.receipt;
        let accepted = steering.admit_active_steering(text, receipt.clone());
        if !accepted {
            receipt.store(SteeringDelivery::NotApplied);
            return Some(FeedbackResult::Waiting);
        }
        guard.feedback.push(entry);
        Some(FeedbackResult::Receipt(SteeringDelivery::Queued))
    }

    /// Every feedback delivery change the caller has not yet acknowledged.
    #[must_use]
    pub fn feedback_updates(&self) -> Vec<FeedbackUpdate> {
        let guard = self.slots.lock().expect("nothing panics holding managed-owner slots");
        guard
            .feedback
            .iter()
            .filter_map(|item| {
                let delivery = item.receipt.load();
                if delivery == item.reported {
                    return None;
                }
                Some(FeedbackUpdate {
                    child_id: item.child_id.clone(),
                    operation_id: item.operation_id.clone(),
                    delivery,
                })
            })
            .collect()
    }

    /// Marks one delivery receipt as reported by the caller.
    pub fn acknowledge_feedback(&self, child_id: &SessionId, operation_id: &str, delivery: SteeringDelivery) {
        let mut guard = self.slots.lock().expect("nothing panics holding managed-owner slots");
        for item in &mut guard.feedback {
            if item.child_id.as_str() != child_id.as_str() || item.operation_id != operation_id {
                continue;
            }
            if item.receipt.load() == delivery {
                item.reported = delivery;
            }
            return;
        }
    }

    /// Waits up to `within` for one child, then reads durable state.
    ///
    /// # Errors
    ///
    /// [`WaitError::StateUnavailable`] when the registry cannot be read or when
    /// completion could not be published, and [`WaitError::ChildUnavailable`]
    /// when the child is absent from durable state.
    pub async fn wait(
        &self,
        store: &mut dyn crate::scheduler_persistence::ManagedRecords,
        child_id: &SessionId,
        within: Duration,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
    ) -> Result<Observation, WaitError> {
        let registration = {
            let mut guard = self.slots.lock().expect("nothing panics holding managed-owner slots");
            guard
                .slots
                .iter_mut()
                .find(|slot| &slot.child_id == child_id)
                .map(|slot| {
                    slot.waiters += 1;
                    SlotWaitRegistration {
                        slots: &self.slots,
                        child_id,
                        done: slot.done.clone(),
                    }
                })
        };
        let Some(registration) = registration else {
            return super::observe(store, child_id, clock, timer, cancel).await;
        };
        let _ = registration.done.wait(timer, within).await;
        let completion = {
            let guard = self.slots.lock().expect("nothing panics holding managed-owner slots");
            guard
                .slots
                .iter()
                .find(|slot| &slot.child_id == child_id)
                .map(|slot| match &slot.completion {
                    SlotCompletion::Running => None,
                    SlotCompletion::Published(observation) => {
                        let mut observation = observation.clone();
                        observation.metrics = slot.metrics.snapshot();
                        Some(Ok(observation))
                    }
                    SlotCompletion::Unpublished => Some(Err(WaitError::StateUnavailable)),
                })
        };
        drop(registration);
        self.try_reap_completed(child_id);
        match completion.flatten() {
            Some(settled) => settled,
            None => super::observe(store, child_id, clock, timer, cancel).await,
        }
    }

    /// Cancels one running child without waiting for it to finish.
    ///
    /// # Errors
    ///
    /// [`CancelError::ChildUnavailable`] when the child is absent, or
    /// [`CancelError::AlreadySettling`] after durable completion admission.
    pub fn cancel(&self, child_id: &SessionId) -> Result<CancelOutcome, CancelError> {
        let worker = {
            let mut guard = self.slots.lock().expect("managed owner slots");
            let slot = guard
                .slots
                .iter_mut()
                .find(|slot| &slot.child_id == child_id)
                .ok_or(CancelError::ChildUnavailable)?;
            if slot.completion != SlotCompletion::Running {
                return Ok(
                    if matches!(&slot.completion, SlotCompletion::Published(observation)
                    if observation.outcome == Some(crate::child_state::WorkOutcome::Cancelled))
                    {
                        CancelOutcome::AlreadyCancelled
                    } else {
                        CancelOutcome::AlreadySettled
                    },
                );
            }
            if slot.publication_admitted {
                return Err(CancelError::AlreadySettling);
            }
            slot.cancel.cancel();
            slot.worker.clone()
        };
        if let Some(worker) = worker {
            worker.cancel_approval_turn();
        }
        Ok(CancelOutcome::Requested)
    }

    /// Cancels one child and waits for its slot to finish.
    pub async fn cancel_and_join(
        &self,
        store: &mut dyn crate::scheduler_persistence::ManagedRecords,
        child_id: &SessionId,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
    ) {
        let (done, worker) = {
            let mut guard = self.slots.lock().expect("nothing panics holding managed-owner slots");
            let Some(slot) = guard.slots.iter_mut().find(|slot| &slot.child_id == child_id) else {
                return;
            };
            let worker = if slot.completion == SlotCompletion::Running && !slot.publication_admitted {
                slot.cancel.cancel();
                slot.worker.clone()
            } else {
                None
            };
            (slot.done.clone(), worker)
        };
        if let Some(worker) = worker {
            worker.cancel_approval_turn();
        }
        let _ = done.wait(timer, Duration::from_secs(3600)).await;
        self.try_reap_completed(child_id);
        let _ = store;
        let _ = clock;
        let _ = timer;
        let _ = cancel;
    }

    /// Refuses new slots and cancels every running one.
    ///
    /// Callers should wait for each slot's [`ChildWaiter`] after this returns.
    pub fn close(&self) {
        let workers = {
            let mut guard = self.slots.lock().expect("managed owner slots");
            guard.closed = true;
            guard
                .slots
                .iter_mut()
                .filter_map(|slot| {
                    if slot.completion != SlotCompletion::Running || slot.publication_admitted {
                        return None;
                    }
                    slot.shutdown = true;
                    slot.cancel.cancel();
                    slot.worker.clone()
                })
                .collect::<Vec<_>>()
        };
        for worker in workers {
            worker.cancel_approval_turn();
        }
    }

    /// Drops every slot after [`Self::close`] has cancelled them.
    pub async fn join_all(&self, timer: &dyn Timer) {
        let waiters: Vec<ChildWaiter> = {
            let guard = self.slots.lock().expect("nothing panics holding managed-owner slots");
            guard.slots.iter().map(|slot| slot.done.clone()).collect()
        };
        for waiter in waiters {
            let _ = waiter.wait(timer, Duration::from_secs(3600)).await;
        }
        let mut guard = self.slots.lock().expect("nothing panics holding managed-owner slots");
        guard.slots.clear();
        guard.feedback.clear();
    }

    /// Publishes one slot's outcome and signals its waiters.
    ///
    /// Completion admission serializes the stop decision after taking the
    /// durable lock. A late stop gets `AlreadySettling`, instead of blocking
    /// the cooperative runtime while the registry write is in progress.
    pub async fn complete_slot(
        &self,
        store: &mut dyn crate::scheduler_persistence::ManagedRecords,
        child_id: &SessionId,
        outcome: OneOutcome,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
    ) {
        if self
            .slots
            .lock()
            .expect("managed owner slots")
            .slots
            .iter()
            .find(|slot| &slot.child_id == child_id)
            .is_some_and(|slot| !completion_is_current(slot, &outcome.work_id))
        {
            return;
        }
        let completed_work = outcome.work_id.clone();
        let completed: Result<Observation, FinishError> = async {
            let _lock = store.acquire_lock(clock, timer, cancel).await?;
            let mut registry = store.load().await?;
            let child = registry
                .find_by_id(child_id.as_str())
                .ok_or(crate::child_state::RegistryError::ChildNotFound)?;
            if child.active.as_ref().map(|work| work.id.as_str()) != Some(outcome.work_id.as_str()) {
                return Err(crate::child_state::RegistryError::StaleWork.into());
            }
            let mut outcome = outcome;
            {
                let mut guard = self.slots.lock().expect("managed owner slots");
                if let Some(slot) = guard.slots.iter_mut().find(|slot| &slot.child_id == child_id) {
                    if slot
                        .expected_work
                        .as_ref()
                        .is_some_and(|work| work.as_str() != outcome.work_id)
                    {
                        return Err(crate::child_state::RegistryError::StaleWork.into());
                    }
                    if self.parent_cancel.as_ref().is_some_and(CancelToken::is_cancelled) {
                        slot.cancel.cancel();
                    }
                    if slot.shutdown {
                        outcome.outcome = crate::child_state::WorkOutcome::Interrupted;
                        outcome.failure = None;
                    } else if slot.cancel.is_cancelled() {
                        outcome.outcome = crate::child_state::WorkOutcome::Cancelled;
                        outcome.failure = None;
                    }
                    slot.publication_admitted = true;
                }
            }
            registry.finish(child_id.as_str(), &outcome.work_id, outcome.outcome, outcome.failure)?;
            store.save(&registry).await?;
            let child = registry
                .find_by_id(child_id.as_str())
                .ok_or(crate::child_state::RegistryError::ChildNotFound)?;
            Ok(Observation {
                phase: child.phase,
                outcome: child.last_outcome,
                failure: child.last_failure.clone(),
                metrics: Default::default(),
            })
        }
        .await;
        if let Err(error) = &completed {
            trace_finish_failure(&self.tracer, error);
        }
        let mut guard = self.slots.lock().expect("nothing panics holding managed-owner slots");
        if let Some(slot) = guard.slots.iter_mut().find(|slot| &slot.child_id == child_id) {
            if !completion_is_current(slot, &completed_work) {
                return;
            }
            slot.completion = if let Ok(observation) = completed {
                SlotCompletion::Published(observation)
            } else {
                SlotCompletion::Unpublished
            };
            slot.done.signal();
        }
    }

    fn try_reap_completed(&self, child_id: &SessionId) {
        let slot = {
            let mut guard = self.slots.lock().expect("nothing panics holding managed-owner slots");
            let Some(index) = guard.slots.iter().position(|slot| {
                slot.child_id.as_str() == child_id.as_str()
                    && !matches!(slot.completion, SlotCompletion::Running)
                    && slot.waiters == 0
            }) else {
                return;
            };
            guard.slots.swap_remove(index)
        };
        destroy_slot(slot);
    }
}

/// One caller counted among a slot's waiters, uncounted when it goes away.
///
/// A wait future can be dropped mid-await when its caller is cancelled; the
/// count has to come down then too, or [`Owner::start`] would wait forever
/// for a waiter that no longer exists.
struct SlotWaitRegistration<'owner> {
    slots: &'owner Arc<Mutex<OwnerSlots>>,
    child_id: &'owner SessionId,
    done: ChildWaiter,
}

impl Drop for SlotWaitRegistration<'_> {
    fn drop(&mut self) {
        let released = {
            let mut guard = self.slots.lock().expect("nothing panics holding managed-owner slots");
            if let Some(slot) = guard.slots.iter_mut().find(|slot| &slot.child_id == self.child_id) {
                slot.waiters = slot.waiters.saturating_sub(1);
            }
            std::mem::take(&mut guard.waiters_released)
        };
        for waker in released {
            waker.wake();
        }
    }
}

fn feedback_replay_locked(
    feedback: &[FeedbackEntry],
    operation_id: &str,
    fingerprint: ContentHash,
) -> Option<FeedbackResult> {
    for item in feedback {
        if item.operation_id != operation_id {
            continue;
        }
        return Some(if item.fingerprint == fingerprint {
            FeedbackResult::Receipt(item.receipt.load())
        } else {
            FeedbackResult::Conflict
        });
    }
    None
}

fn purge_acknowledged_feedback(feedback: &mut Vec<FeedbackEntry>, child_id: &SessionId) {
    feedback.retain(|item| {
        !(item.child_id.as_str() == child_id.as_str()
            && item.receipt.load() != SteeringDelivery::Queued
            && item.reported == item.receipt.load())
    });
}

fn destroy_slot(slot: SlotState) {
    debug_assert_eq!(slot.route.refs, 0, "destroying a slot while its route is still pinned");
    debug_assert_eq!(slot.waiters, 0, "destroying a slot while a waiter holds it");
    let _ = slot;
}
