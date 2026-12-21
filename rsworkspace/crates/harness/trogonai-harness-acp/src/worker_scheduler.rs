//! Host-authorized activation of bounded, independently queued worker scopes.

use std::cell::RefCell;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, VecDeque};
use std::future::poll_fn;
use std::num::NonZeroUsize;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::task::Poll;

use async_trait::async_trait;
use futures_util::future::{Either, select};
use trogonai_harness_agent::external_subscription::{MAX_SUBSCRIPTIONS, ProducerGeneration, SubscriptionReceipt};
use trogonai_harness_agent::external_work::ProducerId;
use trogonai_harness_agent::portable_journal::{InputKind, JournalError, JournalInputId, JournalState};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::handoff::{HandoffStore, Settlement};
use trogonai_harness_host::http::HttpTransport;
use trogonai_harness_host::journal::JournalId;
use trogonai_harness_host::scope_lifecycle::{ScopeDisposition, ScopeStatus};
use trogonai_harness_types::{SessionId, UnixMillis};

use crate::worker_handoff::{WorkerError, WorkerInbox, WorkerSession};

/// Independent finite limits for host registration and activation hints.
#[derive(Debug, Clone, Copy)]
pub struct SchedulerBounds {
    /// Maximum registered session scopes, including idle scopes.
    pub registered_scopes: NonZeroUsize,
    /// Maximum scopes retained in the ready queue.
    pub ready_scopes: NonZeroUsize,
    /// Maximum retained bytes of hint identifiers, including active workers.
    pub hint_bytes: NonZeroUsize,
    /// Maximum claimed workers whose execution resources remain retained.
    pub active_workers: NonZeroUsize,
}

/// Canonical identities supplied by trusted host configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerBinding {
    /// Session whose turn the host permits the worker to execute.
    pub session: SessionId,
    /// Host-owned journal backing that session.
    pub journal: JournalId,
}

/// Host capability that opens and claims a worker without running its turn.
///
/// The host supplies the worker identity, predecessor and deadline from its
/// authoritative records. Scheduling hints cannot supply those values. A
/// successful activation may hold a claim, but must not invoke the model or
/// execute tools before returning the worker to the scheduler.
#[async_trait(?Send)]
pub trait WorkerActivationSource<T: HttpTransport + Clone + 'static> {
    /// Opens and claims the registered binding under current host authority.
    async fn activate(&self, binding: &WorkerBinding) -> Result<WorkerSession<T>, WorkerError>;

    /// Whether releasing this source preserves every unreturned claim's recovery.
    fn is_quiescent(&self) -> bool {
        true
    }

    /// Acknowledges recovery for claims left behind by cancelled activation.
    /// Failure or cancellation must retain the source's exact recovery identity.
    async fn recover_cancelled(&self) -> Result<(), WorkerError> {
        Ok(())
    }
}

/// An opaque capability returned only by explicit host registration.
#[derive(Clone)]
pub struct RegisteredScope {
    owner: Rc<()>,
    id: u64,
}

impl RegisteredScope {
    pub(crate) fn same_registration(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.owner, &other.owner) && self.id == other.id
    }
}

/// Which independently bounded scheduler resource was unavailable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapacityKind {
    /// No additional scope metadata can be registered.
    RegisteredScopes,
    /// The bounded ready queue cannot retain another scope.
    ReadyScopes,
    /// The retained hint identifiers would exceed their byte budget.
    HintBytes,
    /// Every active worker permit is retained.
    ActiveWorkers,
    /// Retained producer bindings reached the journal's subscription identity bound.
    SubscriptionBindings,
}

/// Scheduling disposition; this is never an acknowledgement of durable input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HintDisposition {
    /// The readiness hint was retained.
    Queued,
    /// The exact hint is already retained for this scope.
    Duplicate,
    /// Durable work remains discoverable, but this scheduling hint was refused.
    Deferred(CapacityKind),
}

/// Bounded accounting from one rescan of host-registered durable scopes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RescanReport {
    /// Previously idle scopes added to the ready queue.
    pub queued_scopes: usize,
    /// Eligible scopes whose durable work exceeded ready admission capacity.
    pub deferred_scopes: usize,
}

/// Current retained scheduler resources, independent of journal byte counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SchedulerStats {
    /// Host-registered canonical scope records.
    pub registered_scopes: usize,
    /// Scopes retained in the ready queue.
    pub ready_scopes: usize,
    /// Exact retained hint identifier bytes.
    pub hint_bytes: usize,
    /// Activation reservations and workers retaining their execution permits.
    pub active_workers: usize,
}

/// Why host-authorized scheduling could not proceed.
#[derive(Debug, thiserror::Error)]
pub enum SchedulerError {
    /// The scheduler cannot currently provide activation.
    #[error("worker scheduling is unavailable")]
    Unavailable,
    /// A registered scope still retains an activation, worker or admitted operation.
    #[error("worker registration is busy")]
    Busy,
    /// The token does not belong to this scheduler's registered scopes.
    #[error("worker scope is not registered with this scheduler")]
    Unregistered,
    /// The host closed this scope permanently for this scheduler instance.
    #[error("worker scope is closed")]
    Closed,
    /// Only an explicit host action may resume this stopped scope.
    #[error("worker scope is stopped")]
    Stopped,
    /// Session or journal metadata is already registered.
    #[error("worker binding is already registered")]
    DuplicateBinding,
    /// The independently bounded resource cannot admit work.
    #[error("worker scheduler capacity exceeded: {0:?}")]
    Capacity(CapacityKind),
    /// The host returned a worker for another session or journal.
    #[error("claimed worker does not match the registered session and journal")]
    BindingMismatch,
    /// The durable queue could not be reconstructed.
    #[error(transparent)]
    Journal(#[from] JournalError),
    /// The host could not claim or settle a worker.
    #[error(transparent)]
    Worker(#[from] WorkerError),
}

/// A portable host adapter for explicit registration, readiness and activation.
pub struct WorkerScheduler<T: HttpTransport + Clone + 'static> {
    state: Rc<RefCell<State<T>>>,
}

impl<T: HttpTransport + Clone + 'static> WorkerScheduler<T> {
    /// Constructs an idle scheduler without opening runtime execution resources.
    #[must_use]
    pub fn new(bounds: SchedulerBounds) -> Self {
        Self {
            state: Rc::new(RefCell::new(State {
                bounds,
                owner: Rc::new(()),
                scopes: BTreeMap::new(),
                ready: VecDeque::new(),
                next_id: 0,
                ready_after: None,
                active: 0,
                hint_bytes: 0,
            })),
        }
    }

    /// Registers trusted host metadata and an activation capability without running it.
    pub fn register(
        &self,
        binding: WorkerBinding,
        store: Arc<dyn HandoffStore>,
        source: Rc<dyn WorkerActivationSource<T>>,
    ) -> Result<RegisteredScope, SchedulerError> {
        let mut state = self.state.borrow_mut();
        if state
            .scopes
            .values()
            .any(|scope| scope.binding.session == binding.session || scope.binding.journal == binding.journal)
        {
            return Err(SchedulerError::DuplicateBinding);
        }
        if state.scopes.len() >= state.bounds.registered_scopes.get() {
            return Err(SchedulerError::Capacity(CapacityKind::RegisteredScopes));
        }
        let id = state.next_id.checked_add(1).ok_or(SchedulerError::Unavailable)?;
        state.next_id = id;
        state.scopes.insert(
            id,
            Scope {
                binding,
                store,
                source,
                status: Status::Eligible,
                queued: false,
                active: false,
                admitted_operations: 0,
                discovered: false,
                active_discovered: false,
                hints: Vec::new(),
                active_hints: Vec::new(),
                subscriptions: Vec::new(),
                active_subscriptions: Vec::new(),
                stop: None,
            },
        );
        Ok(RegisteredScope {
            owner: state.owner.clone(),
            id,
        })
    }

    pub(crate) fn admit_operation(&self, scope: &RegisteredScope) -> Result<RegistrationOperation<T>, SchedulerError> {
        let mut state = self.state.borrow_mut();
        let (id, scope) = state.resolve_mut(scope)?;
        scope.admitted_operations = scope
            .admitted_operations
            .checked_add(1)
            .ok_or(SchedulerError::Unavailable)?;
        Ok(RegistrationOperation {
            state: Rc::downgrade(&self.state),
            id,
        })
    }

    pub(crate) fn take_registration(&self, scope: &RegisteredScope) -> Result<RemovedRegistration<T>, SchedulerError> {
        let source = {
            let state = self.state.borrow();
            let id = state.resolve(scope)?;
            if state.scopes[&id].active || state.scopes[&id].admitted_operations != 0 {
                return Err(SchedulerError::Busy);
            }
            state.scopes[&id].source.clone()
        };
        if !source.is_quiescent() {
            return Err(SchedulerError::Busy);
        }
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let id = state.resolve(scope)?;
        let Entry::Occupied(entry) = state.scopes.entry(id) else {
            return Err(SchedulerError::Unregistered);
        };
        if !Rc::ptr_eq(&source, &entry.get().source) {
            return Err(SchedulerError::Unregistered);
        }
        if entry.get().active || entry.get().admitted_operations != 0 {
            return Err(SchedulerError::Busy);
        }
        let scope = entry.remove();
        state.hint_bytes -= hint_bytes(&scope.hints) + hint_bytes(&scope.active_hints);
        state.ready.retain(|queued| *queued != id);
        state.refill();
        Ok(RemovedRegistration { _scope: scope })
    }

    pub(crate) async fn recover_source(&self, scope: &RegisteredScope) -> Result<(), SchedulerError> {
        let source = {
            let state = self.state.borrow();
            let id = state.resolve(scope)?;
            if state.scopes[&id].active {
                return Err(SchedulerError::Busy);
            }
            state.scopes[&id].source.clone()
        };
        source.recover_cancelled().await?;
        if !source.is_quiescent() {
            return Err(SchedulerError::Busy);
        }
        let state = self.state.borrow();
        let id = state.resolve(scope)?;
        if !Rc::ptr_eq(&source, &state.scopes[&id].source) {
            return Err(SchedulerError::Unregistered);
        }
        if state.scopes[&id].active {
            return Err(SchedulerError::Busy);
        }
        Ok(())
    }

    /// Retains a bounded hint for a registered scope, without accepting input.
    pub fn notify(&self, scope: &RegisteredScope, hint: JournalInputId) -> Result<HintDisposition, SchedulerError> {
        let mut state = self.state.borrow_mut();
        let id = state.resolve(scope)?;
        state.check_eligible(id)?;
        let record = &state.scopes[&id];
        if record.hints.contains(&hint) || record.active_hints.contains(&hint) {
            state.refill();
            return Ok(HintDisposition::Duplicate);
        }
        if !record.active && !record.queued && state.ready.len() >= state.bounds.ready_scopes.get() {
            return Ok(HintDisposition::Deferred(CapacityKind::ReadyScopes));
        }
        let Some(bytes) = state.hint_bytes.checked_add(hint.as_str().len()) else {
            return Ok(HintDisposition::Deferred(CapacityKind::HintBytes));
        };
        if bytes > state.bounds.hint_bytes.get() {
            return Ok(HintDisposition::Deferred(CapacityKind::HintBytes));
        }
        let (_, record) = state.resolve_mut(scope)?;
        record.hints.push(hint);
        state.hint_bytes = bytes;
        state.refill();
        Ok(HintDisposition::Queued)
    }

    pub(crate) fn discover_subscription(
        &self,
        scope: &RegisteredScope,
        producer: ProducerId,
        generation: ProducerGeneration,
        now: UnixMillis,
        ready: bool,
    ) -> Result<RescanReport, SchedulerError> {
        let mut state = self.state.borrow_mut();
        let (id, record) = state.resolve_mut(scope)?;
        record.eligibility()?;
        if record.active {
            return Ok(RescanReport::default());
        }
        if let Some(hint) = record
            .subscriptions
            .iter_mut()
            .find(|hint| hint.producer == producer && hint.generation == generation)
        {
            hint.now = hint.now.max(now);
        } else if ready {
            if record.subscriptions.len() == MAX_SUBSCRIPTIONS {
                return Err(SchedulerError::Capacity(CapacityKind::SubscriptionBindings));
            }
            record.subscriptions.push(SubscriptionHint {
                producer,
                generation,
                now,
            });
        }
        if !ready {
            return Ok(RescanReport::default());
        }
        if record.queued {
            return Ok(RescanReport::default());
        }
        Ok(if state.queue(id) {
            RescanReport {
                queued_scopes: 1,
                deferred_scopes: 0,
            }
        } else {
            RescanReport {
                queued_scopes: 0,
                deferred_scopes: 1,
            }
        })
    }

    /// Reconstructs readiness from durable work without running or consuming it.
    pub async fn rescan(&self) -> Result<RescanReport, SchedulerError> {
        let ids = {
            let state = self.state.borrow();
            let mut ids: Vec<_> = state.scopes.keys().copied().collect();
            if let Some(after) = state.ready_after {
                let start = ids.partition_point(|id| *id <= after);
                ids.rotate_left(start);
            }
            ids
        };
        let mut report = RescanReport::default();
        for id in ids {
            let scope = {
                let state = self.state.borrow();
                state
                    .scopes
                    .get(&id)
                    .filter(|scope| scope.status == Status::Eligible && !scope.active)
                    .map(|_| RegisteredScope {
                        owner: state.owner.clone(),
                        id,
                    })
            };
            let Some(scope) = scope else {
                continue;
            };
            let _operation = self.admit_operation(&scope)?;
            let inbox = {
                let state = self.state.borrow();
                let scope = &state.scopes[&id];
                WorkerInbox::new(scope.store.clone(), scope.binding.journal.clone())
            };
            let work = inbox.reconnect().await?;
            if !runnable(&work) {
                continue;
            }
            let discovered = self.state.borrow_mut().discover(id);
            report.queued_scopes += discovered.queued_scopes;
            report.deferred_scopes += discovered.deferred_scopes;
        }
        Ok(report)
    }

    /// Lazily claims the next eligible scope while retaining its execution permit.
    pub async fn next(&self) -> Result<Option<ScheduledWorker<T>>, SchedulerError> {
        let candidates = self.state.borrow().ready.len();
        for _ in 0..candidates {
            let reserved = {
                let mut state = self.state.borrow_mut();
                let Some(&id) = state.ready.front() else {
                    return Ok(None);
                };
                if state.active >= state.bounds.active_workers.get() {
                    return Err(SchedulerError::Capacity(CapacityKind::ActiveWorkers));
                }
                state.ready.pop_front();
                #[expect(clippy::expect_used, reason = "removing a scope also takes its id out of `ready`")]
                let scope = state.scopes.get_mut(&id).expect("registered ready scope");
                scope.queued = false;
                if scope.status != Status::Eligible || scope.active {
                    continue;
                }
                scope.active = true;
                scope.active_discovered = std::mem::take(&mut scope.discovered);
                scope.active_hints = std::mem::take(&mut scope.hints);
                scope.active_subscriptions = std::mem::take(&mut scope.subscriptions);
                let stop = CancelToken::new();
                scope.stop = Some(stop.clone());
                let reservation = (
                    id,
                    scope.binding.clone(),
                    scope.store.clone(),
                    scope.source.clone(),
                    stop,
                    scope.active_discovered || !scope.active_hints.is_empty(),
                    scope.active_subscriptions.clone(),
                );
                state.active += 1;
                reservation
            };
            let (id, binding, store, source, stop, unguarded, subscriptions) = reserved;
            let mut lease = Lease {
                state: Rc::downgrade(&self.state),
                id,
                restore: true,
            };
            let policy = store.scope_status(&binding.journal).await.map_err(WorkerError::from)?;
            active_scope(policy)?;
            let work = WorkerInbox::new(store.clone(), binding.journal.clone())
                .reconnect()
                .await?;
            self.state.borrow().check_eligible(id)?;
            if !runnable(&work) {
                lease.restore = false;
                drop(lease);
                continue;
            }
            let observation = if unguarded {
                None
            } else {
                let receipts = ready_subscriptions(&work, &subscriptions);
                if receipts.is_empty() {
                    lease.restore = false;
                    drop(lease);
                    continue;
                }
                Some(receipts)
            };
            let activation = Box::pin(source.activate(&binding));
            let cancellation = Box::pin(stop.cancelled());
            let worker = match select(activation, cancellation).await {
                Either::Left((worker, _)) => worker?,
                Either::Right(_) => {
                    self.state.borrow().check_eligible(id)?;
                    return Err(SchedulerError::Unavailable);
                }
            };
            let current_policy = store.scope_status(&binding.journal).await.map_err(WorkerError::from)?;
            active_scope(current_policy)?;
            if current_policy.generation != policy.generation {
                return Err(WorkerError::from(trogonai_harness_host::handoff::HandoffError::Fenced).into());
            }
            if worker.session_id() != &binding.session || worker.claim_receipt().journal_id() != &binding.journal {
                return Err(SchedulerError::BindingMismatch);
            }
            let eligible = self.state.borrow().check_eligible(id);
            if let Err(error) = eligible {
                worker.engine_stop().await.map_err(WorkerError::from)?;
                return Err(error);
            }
            let subscription = observation.map(|receipts| SubscriptionContinuation {
                inbox: WorkerInbox::new(store, binding.journal.clone()),
                receipts,
            });
            return Ok(Some(ScheduledWorker {
                binding,
                worker,
                lease,
                stop,
                subscription,
            }));
        }
        Ok(None)
    }

    /// Prevents callback hints and rescans from resuming a stopped scope.
    pub fn stop(&self, scope: &RegisteredScope) -> Result<(), SchedulerError> {
        self.change_status(scope, Status::Stopped)
    }

    /// Closes one scope to future activation and signals retained work to stop.
    pub fn close(&self, scope: &RegisteredScope) -> Result<(), SchedulerError> {
        self.change_status(scope, Status::Closed)
    }

    /// Copies the retained resource counts without consulting any execution source.
    #[must_use]
    pub fn stats(&self) -> SchedulerStats {
        let state = self.state.borrow();
        SchedulerStats {
            registered_scopes: state.scopes.len(),
            ready_scopes: state.ready.len(),
            hint_bytes: state.hint_bytes,
            active_workers: state.active,
        }
    }

    fn change_status(&self, scope: &RegisteredScope, status: Status) -> Result<(), SchedulerError> {
        let stop = {
            let mut state = self.state.borrow_mut();
            let (id, scope) = state.resolve_mut(scope)?;
            if scope.status == Status::Closed && status != Status::Closed {
                return Err(SchedulerError::Closed);
            }
            scope.status = status;
            scope.queued = false;
            scope.discovered = false;
            let released = hint_bytes(&scope.hints);
            scope.hints.clear();
            scope.subscriptions.clear();
            let stop = scope.stop.clone();
            state.hint_bytes -= released;
            state.ready.retain(|queued| *queued != id);
            state.refill();
            stop
        };
        if let Some(stop) = stop {
            stop.cancel();
        }
        Ok(())
    }
}

/// A claimed worker whose execution permit survives until terminal or drop.
pub struct ScheduledWorker<T: HttpTransport + Clone + 'static> {
    binding: WorkerBinding,
    worker: WorkerSession<T>,
    lease: Lease<T>,
    stop: CancelToken,
    subscription: Option<SubscriptionContinuation>,
}

impl<T: HttpTransport + Clone + 'static> ScheduledWorker<T> {
    /// The canonical host binding selected for this activation.
    #[must_use]
    pub const fn binding(&self) -> &WorkerBinding {
        &self.binding
    }

    /// Drives admission and its returned task while retaining the owned permit.
    pub async fn run(mut self) -> Result<Settlement, SchedulerError> {
        let completed = {
            let mut work = Box::pin(async {
                if let Some(subscription) = &self.subscription {
                    let state = subscription.inbox.reconnect().await?;
                    if !subscription
                        .receipts
                        .iter()
                        .any(|receipt| state.subscriptions().observation_applied(receipt))
                    {
                        self.worker.engine_stop().await?;
                        return Ok(Settlement::EngineStopped);
                    }
                }
                let task = self.worker.run().await?;
                task.await
            });
            let guarded = Box::pin(poll_fn(|cx| {
                if self.stop.is_cancelled() {
                    return Poll::Ready(None);
                }
                let result = work.as_mut().poll(cx);
                if self.stop.is_cancelled() {
                    return Poll::Ready(None);
                }
                result.map(Some)
            }));
            let cancellation = Box::pin(self.stop.cancelled());
            match select(guarded, cancellation).await {
                Either::Left((result, _)) => result,
                Either::Right(_) => None,
            }
        };
        if let Some(result) = completed {
            if result.is_ok() {
                self.lease.restore = false;
            }
            return result.map_err(Into::into);
        }
        self.worker.engine_stop().await.map_err(WorkerError::from)?;
        self.lease.restore = false;
        Ok(Settlement::EngineStopped)
    }

    /// Confirms engine stop before releasing this worker's execution permit.
    pub async fn cancel(mut self) -> Result<(), SchedulerError> {
        self.stop.cancel();
        self.worker.engine_stop().await.map_err(WorkerError::from)?;
        self.lease.restore = false;
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Eligible,
    Stopped,
    Closed,
}

struct Scope<T: HttpTransport + Clone + 'static> {
    binding: WorkerBinding,
    store: Arc<dyn HandoffStore>,
    source: Rc<dyn WorkerActivationSource<T>>,
    status: Status,
    queued: bool,
    active: bool,
    admitted_operations: usize,
    discovered: bool,
    active_discovered: bool,
    hints: Vec<JournalInputId>,
    active_hints: Vec<JournalInputId>,
    subscriptions: Vec<SubscriptionHint>,
    active_subscriptions: Vec<SubscriptionHint>,
    stop: Option<CancelToken>,
}

impl<T: HttpTransport + Clone + 'static> Scope<T> {
    fn eligibility(&self) -> Result<(), SchedulerError> {
        match self.status {
            Status::Eligible => Ok(()),
            Status::Stopped => Err(SchedulerError::Stopped),
            Status::Closed => Err(SchedulerError::Closed),
        }
    }
}

pub(crate) struct RemovedRegistration<T: HttpTransport + Clone + 'static> {
    _scope: Scope<T>,
}

#[derive(Clone)]
struct SubscriptionHint {
    producer: ProducerId,
    generation: ProducerGeneration,
    now: UnixMillis,
}

struct SubscriptionContinuation {
    inbox: WorkerInbox,
    receipts: Vec<SubscriptionReceipt>,
}

fn ready_subscriptions(state: &JournalState, hints: &[SubscriptionHint]) -> Vec<SubscriptionReceipt> {
    if state
        .open_turn()
        .is_none_or(|open| open.ambiguous_calls().next().is_some())
    {
        return Vec::new();
    }
    hints
        .iter()
        .flat_map(|hint| {
            state
                .subscriptions()
                .ready_observations(&hint.producer, hint.generation, hint.now)
        })
        .collect()
}

struct State<T: HttpTransport + Clone + 'static> {
    bounds: SchedulerBounds,
    owner: Rc<()>,
    scopes: BTreeMap<u64, Scope<T>>,
    ready: VecDeque<u64>,
    next_id: u64,
    ready_after: Option<u64>,
    active: usize,
    hint_bytes: usize,
}

impl<T: HttpTransport + Clone + 'static> State<T> {
    fn resolve(&self, scope: &RegisteredScope) -> Result<u64, SchedulerError> {
        if !Rc::ptr_eq(&scope.owner, &self.owner) || !self.scopes.contains_key(&scope.id) {
            return Err(SchedulerError::Unregistered);
        }
        Ok(scope.id)
    }

    /// The scope `scope` names, with its id, when it is registered here.
    fn resolve_mut(&mut self, scope: &RegisteredScope) -> Result<(u64, &mut Scope<T>), SchedulerError> {
        if !Rc::ptr_eq(&scope.owner, &self.owner) {
            return Err(SchedulerError::Unregistered);
        }
        let record = self.scopes.get_mut(&scope.id).ok_or(SchedulerError::Unregistered)?;
        Ok((scope.id, record))
    }

    fn check_eligible(&self, id: u64) -> Result<(), SchedulerError> {
        self.scopes.get(&id).ok_or(SchedulerError::Unregistered)?.eligibility()
    }

    fn discover(&mut self, id: u64) -> RescanReport {
        let mut report = RescanReport::default();
        let Some(scope) = self.scopes.get_mut(&id) else {
            return report;
        };
        if scope.eligibility().is_err() || scope.active {
            return report;
        }
        scope.discovered = true;
        if scope.queued {
            return report;
        }
        if self.queue(id) {
            report.queued_scopes = 1;
        } else {
            report.deferred_scopes = 1;
        }
        report
    }

    fn queue(&mut self, id: u64) -> bool {
        #[expect(
            clippy::expect_used,
            reason = "callers take `id` from a scope registered here and still held"
        )]
        let scope = self.scopes.get_mut(&id).expect("registered scope");
        if scope.status != Status::Eligible
            || scope.active
            || scope.queued
            || (!scope.discovered && scope.hints.is_empty() && scope.subscriptions.is_empty())
            || self.ready.len() >= self.bounds.ready_scopes.get()
        {
            return false;
        }
        scope.queued = true;
        self.ready.push_back(id);
        self.ready_after = Some(id);
        true
    }

    fn refill(&mut self) {
        if self.ready.len() >= self.bounds.ready_scopes.get() {
            return;
        }
        let mut ids: Vec<_> = self.scopes.keys().copied().collect();
        if let Some(after) = self.ready_after {
            let start = ids.partition_point(|id| *id <= after);
            ids.rotate_left(start);
        }
        for id in ids {
            if self.ready.len() >= self.bounds.ready_scopes.get() {
                break;
            }
            self.queue(id);
        }
    }

    fn release(&mut self, id: u64, restore: bool) {
        #[expect(
            clippy::expect_used,
            reason = "a scope with a live lease is busy, and removing a busy scope is refused"
        )]
        let scope = self.scopes.get_mut(&id).expect("reserved scope remains registered");
        scope.active = false;
        scope.stop = None;
        self.active -= 1;
        if restore && scope.status == Status::Eligible {
            scope.hints.append(&mut scope.active_hints);
            scope.discovered |= scope.active_discovered;
            scope.subscriptions.append(&mut scope.active_subscriptions);
        } else {
            self.hint_bytes -= hint_bytes(&scope.active_hints);
            scope.active_hints.clear();
            scope.active_subscriptions.clear();
        }
        scope.active_discovered = false;
        self.refill();
    }
}

impl<T: HttpTransport + Clone + 'static> Drop for State<T> {
    fn drop(&mut self) {
        for scope in self.scopes.values() {
            if let Some(stop) = &scope.stop {
                stop.cancel();
            }
        }
    }
}

struct Lease<T: HttpTransport + Clone + 'static> {
    state: Weak<RefCell<State<T>>>,
    id: u64,
    restore: bool,
}

#[must_use = "retain the guard until the local operation and its store handles are dropped"]
pub(crate) struct RegistrationOperation<T: HttpTransport + Clone + 'static> {
    state: Weak<RefCell<State<T>>>,
    id: u64,
}

impl<T: HttpTransport + Clone + 'static> Drop for RegistrationOperation<T> {
    fn drop(&mut self) {
        if let Some(state) = self.state.upgrade() {
            let mut state = state.borrow_mut();
            #[expect(
                clippy::expect_used,
                reason = "a scope with admitted operations is busy, and removing a busy scope is refused"
            )]
            let scope = state
                .scopes
                .get_mut(&self.id)
                .expect("admitted operation remains registered");
            scope.admitted_operations -= 1;
        }
    }
}

impl<T: HttpTransport + Clone + 'static> Drop for Lease<T> {
    fn drop(&mut self) {
        if let Some(state) = self.state.upgrade() {
            state.borrow_mut().release(self.id, self.restore);
        }
    }
}

fn hint_bytes(hints: &[JournalInputId]) -> usize {
    hints.iter().map(|hint| hint.as_str().len()).sum()
}

fn active_scope(status: ScopeStatus) -> Result<(), SchedulerError> {
    match status.disposition {
        ScopeDisposition::Active => Ok(()),
        ScopeDisposition::Stopped => Err(SchedulerError::Stopped),
        ScopeDisposition::Closed => Err(SchedulerError::Closed),
    }
}

fn runnable(state: &JournalState) -> bool {
    state.open_turn().is_some()
        || state
            .pending_inputs()
            .any(|input| input.input.kind == InputKind::FollowUp)
}
