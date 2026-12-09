//! Host-owned execution of durable sessions, independent of attached clients.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::future::poll_fn;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::task::Poll;

use futures_util::future::LocalBoxFuture;
use futures_util::stream::{FuturesUnordered, StreamExt};
use futures_util::task::AtomicWaker;

use trogonai_harness_agent::external_subscription::{
    ProducerGeneration, SubscriptionError, SubscriptionEvent, SubscriptionReceipt,
};
use trogonai_harness_agent::external_work::ProducerId;
use trogonai_harness_agent::portable_journal::{JournalError, JournalInputId, JournalState};
use trogonai_harness_host::handoff::{HandoffStore, Settlement};
use trogonai_harness_host::http::HttpTransport;
use trogonai_harness_types::{SessionId, UnixMillis};

use crate::durable_event_replay::{DurableEventCursor, DurableEventPage, ReplayError, ReplayLimit};
use crate::embedding::PromptImage;
use crate::external_subscriptions::SubscriptionInbox;
use crate::worker_handoff::WorkerInbox;
use crate::worker_scheduler::{
    HintDisposition, RegisteredScope, RegistrationOperation, RescanReport, SchedulerBounds, SchedulerError,
    SchedulerStats, WorkerActivationSource, WorkerBinding, WorkerScheduler,
};

/// Why a registered session could not be accessed or driven.
#[derive(Debug, thiserror::Error)]
pub enum SessionHostError {
    /// The host is unavailable or no longer admits work.
    #[error("session host is unavailable")]
    Unavailable,
    /// No host-admitted binding exists for the selected session.
    #[error("session is not registered with this host")]
    Unregistered,
    /// Bounded scheduling or worker execution refused the operation.
    #[error(transparent)]
    Scheduler(#[from] SchedulerError),
    /// Durable input or history could not be acknowledged.
    #[error(transparent)]
    Journal(#[from] JournalError),
    /// A replay cursor or committed observation could not be validated.
    #[error(transparent)]
    Replay(#[from] ReplayError),
    /// Durable subscription intake or its configured producer binding was refused.
    #[error(transparent)]
    Subscription(#[from] SubscriptionError),
}

/// A durable subscription receipt and its independent scheduling outcome.
#[derive(Debug)]
pub struct AcceptedSubscription {
    /// Exact producer delivery acknowledged by the bound durable inbox.
    pub receipt: SubscriptionReceipt,
    /// Readiness failure does not revoke the acknowledged delivery.
    pub scheduling: Result<RescanReport, SessionHostError>,
}

/// Trusted subscription intake bound to one registered session and producer.
///
/// Callback fields cannot choose its store, session or producer authority.
/// Intake never manufactures an idle user turn or interrupts a live provider.
pub struct SubscriptionIngress<T: HttpTransport + Clone + 'static> {
    binding: WorkerBinding,
    producer: ProducerId,
    generation: ProducerGeneration,
    scope: RegisteredScope,
    control: Weak<Control<T>>,
}

impl<T: HttpTransport + Clone + 'static> SubscriptionIngress<T> {
    /// Acknowledges durable intake before independently requesting eligible work.
    pub async fn accept(
        &self,
        event: SubscriptionEvent,
        now: UnixMillis,
    ) -> Result<AcceptedSubscription, SessionHostError> {
        let control = self.control()?;
        let _operation = control.admit_operation(&self.binding.session, &self.scope)?;
        let inbox = control.subscription_inbox(
            &self.binding.session,
            &self.scope,
            self.producer.clone(),
            self.generation,
        )?;
        let receipt = inbox.accept(event, now).await?;
        let scheduling = self.rescan(now).await;
        Ok(AcceptedSubscription { receipt, scheduling })
    }

    /// Rediscovers only this bound producer's safe retained continuation work.
    pub async fn rescan(&self, now: UnixMillis) -> Result<RescanReport, SessionHostError> {
        let control = self.control()?;
        let _operation = control.admit_operation(&self.binding.session, &self.scope)?;
        let inbox = control.subscription_inbox(
            &self.binding.session,
            &self.scope,
            self.producer.clone(),
            self.generation,
        )?;
        let ready = inbox.has_ready_observation(now).await?;
        control.ensure_open()?;
        let report =
            control
                .scheduler
                .discover_subscription(&self.scope, self.producer.clone(), self.generation, now, ready)?;
        control.ready.wake();
        Ok(report)
    }

    fn control(&self) -> Result<Rc<Control<T>>, SessionHostError> {
        let control = self.control.upgrade().ok_or(SessionHostError::Unavailable)?;
        control.ensure_open()?;
        Ok(control)
    }
}

/// A durably accepted input and the independent readiness-hint disposition.
#[derive(Debug)]
pub struct AcceptedInput {
    /// Exact input identity retained by the durable inbox.
    pub input: JournalInputId,
    /// Scheduling failure does not revoke the acknowledged input.
    pub scheduling: Result<HintDisposition, SchedulerError>,
}

/// A worker settlement attributed to its canonical registered session.
#[derive(Debug)]
pub struct SessionCompletion {
    /// Exact binding selected by the scheduler for this activation.
    pub binding: WorkerBinding,
    /// Actual worker settlement after its execution resources are released.
    pub settlement: Settlement,
}

/// Owns bounded worker futures while the application supplies an executor.
///
/// Cancelling a `drive_next` future leaves admitted work owned by the host.
/// Client handles never own workers. Explicit shutdown must be driven to
/// completion to acknowledge settlement of workers returned by activation.
/// Activation sources retain recovery responsibility for claims they have not
/// returned. Explicit shutdown drives source-provided recovery hooks; sources
/// without a hook keep that recovery responsibility. Ordinary host drop only
/// cancels and drops its owned futures.
pub struct SessionHost<T: HttpTransport + Clone + 'static> {
    control: Rc<Control<T>>,
    jobs: FuturesUnordered<HostJob>,
    job_limit: usize,
    shutdown_failed: bool,
    shutdown_error: Option<SessionHostError>,
}

impl<T: HttpTransport + Clone + 'static> SessionHost<T> {
    /// Creates an idle service without opening runtime execution resources.
    #[must_use]
    pub fn new(bounds: SchedulerBounds) -> Self {
        Self {
            control: Rc::new(Control {
                scheduler: Rc::new(WorkerScheduler::new(bounds)),
                sessions: RefCell::new(BTreeMap::new()),
                closed: Cell::new(false),
                ready: AtomicWaker::new(),
            }),
            jobs: FuturesUnordered::new(),
            job_limit: bounds.active_workers.get(),
            shutdown_failed: false,
            shutdown_error: None,
        }
    }

    /// Admits trusted identities and an activation source without running work.
    pub fn register(
        &self,
        binding: WorkerBinding,
        store: Arc<dyn HandoffStore>,
        source: Rc<dyn WorkerActivationSource<T>>,
    ) -> Result<SessionClient<T>, SessionHostError> {
        self.control.ensure_open()?;
        let scope = self
            .control
            .scheduler
            .register(binding.clone(), store.clone(), source)?;
        let inbox = WorkerInbox::new(store.clone(), binding.journal.clone());
        let session = binding.session.clone();
        self.control.sessions.borrow_mut().insert(
            session.clone(),
            Registration {
                binding,
                inbox,
                scope,
                store,
            },
        );
        self.attach(&session)
    }

    /// Removes a quiescent registration without deleting durable journal state.
    ///
    /// Returns [`SchedulerError::Busy`] through [`SessionHostError::Scheduler`]
    /// while activation, execution or an admitted local store operation is held.
    /// Removal revokes existing clients and subscription ingress, including after
    /// the same identity is registered again, and releases host-owned handles.
    /// Cancelling a local operation does not prove remote append cancellation.
    pub fn unregister(&self, session: &SessionId) -> Result<(), SessionHostError> {
        self.control.ensure_open()?;
        let scope = self
            .control
            .sessions
            .borrow()
            .get(session)
            .ok_or(SessionHostError::Unregistered)?
            .scope
            .clone();
        let removed_scope = self.control.scheduler.take_registration(&scope)?;
        #[expect(
            clippy::expect_used,
            reason = "the session was found above and only this method removes it"
        )]
        let removed_registration = self
            .control
            .sessions
            .borrow_mut()
            .remove(session)
            .expect("registered session");
        drop(removed_registration);
        drop(removed_scope);
        self.control.ready.wake();
        Ok(())
    }

    /// Attaches a client without activating, consuming, or cancelling work.
    pub fn attach(&self, session: &SessionId) -> Result<SessionClient<T>, SessionHostError> {
        self.control.ensure_open()?;
        let sessions = self.control.sessions.borrow();
        let registered = sessions.get(session).ok_or(SessionHostError::Unregistered)?;
        Ok(SessionClient {
            binding: registered.binding.clone(),
            scope: registered.scope.clone(),
            control: Rc::downgrade(&self.control),
        })
    }

    /// Binds trusted subscription configuration to an already registered session.
    ///
    /// The host supplies producer identity and generation independently of
    /// callback fields. Accepted data cannot create a new idle user turn.
    pub fn subscription_ingress(
        &self,
        session: &SessionId,
        producer: ProducerId,
        generation: ProducerGeneration,
    ) -> Result<SubscriptionIngress<T>, SessionHostError> {
        self.control.ensure_open()?;
        let sessions = self.control.sessions.borrow();
        let registered = sessions.get(session).ok_or(SessionHostError::Unregistered)?;
        Ok(SubscriptionIngress {
            binding: registered.binding.clone(),
            producer,
            generation,
            scope: registered.scope.clone(),
            control: Rc::downgrade(&self.control),
        })
    }

    /// Discovers registered durable work without running or consuming it.
    pub async fn rescan(&self) -> Result<RescanReport, SessionHostError> {
        self.control.ensure_open()?;
        let report = self.control.scheduler.rescan().await?;
        self.control.ready.wake();
        Ok(report)
    }

    /// Drives owned admissions and workers until one settles or no work remains.
    pub async fn drive_next(&mut self) -> Result<Option<SessionCompletion>, SessionHostError> {
        self.control.ensure_open()?;
        poll_fn(|cx| {
            self.control.ready.register(cx.waker());
            loop {
                self.fill_ready();
                match self.jobs.poll_next_unpin(cx) {
                    Poll::Ready(Some(Ok(Some(completed)))) => {
                        return Poll::Ready(Ok(Some(completed)));
                    }
                    Poll::Ready(Some(Ok(None))) => {}
                    Poll::Ready(Some(Err(JobError::Admission(error)))) => {
                        return Poll::Ready(Err(error.into()));
                    }
                    Poll::Ready(Some(Err(JobError::Execution(error)))) => {
                        self.shutdown_failed = true;
                        return Poll::Ready(Err(error.into()));
                    }
                    Poll::Ready(None) => return Poll::Ready(Ok(None)),
                    Poll::Pending => {
                        if self.jobs.len() == self.job_limit || self.control.scheduler.stats().ready_scopes == 0 {
                            return Poll::Pending;
                        }
                    }
                }
            }
        })
        .await
    }

    /// Stops admission and drains received workers through durable engine stop.
    ///
    /// If this future is cancelled, stopped work remains host-owned for a
    /// subsequent shutdown call to finish draining. Pending activation is
    /// cancelled under the activation source's contract. A source can require
    /// recovery acknowledgement before shutdown succeeds. Failed source recovery
    /// remains retryable on this host.
    pub async fn shutdown(&mut self) -> Result<(), SessionHostError> {
        if !self.control.closed.replace(true) {
            let scopes = self
                .control
                .sessions
                .borrow()
                .values()
                .map(|registered| registered.scope.clone())
                .collect::<Vec<_>>();
            for scope in scopes {
                if let Err(error) = self.control.scheduler.stop(&scope) {
                    self.retain_shutdown_error(error.into());
                }
            }
            self.control.ready.wake();
        }
        while let Some(result) = self.jobs.next().await {
            match result {
                Ok(_) | Err(JobError::Admission(SchedulerError::Stopped | SchedulerError::Closed)) => {}
                Err(JobError::Admission(error) | JobError::Execution(error)) => {
                    self.retain_shutdown_error(error.into());
                }
            }
        }
        let scopes = self
            .control
            .sessions
            .borrow()
            .values()
            .map(|registered| registered.scope.clone())
            .collect::<Vec<_>>();
        for scope in scopes {
            self.control.scheduler.recover_source(&scope).await?;
        }
        if let Some(error) = self.shutdown_error.take() {
            Err(error)
        } else if self.shutdown_failed {
            Err(SessionHostError::Unavailable)
        } else {
            Ok(())
        }
    }

    /// Returns retained registration, readiness and execution-permit counts.
    #[must_use]
    pub fn stats(&self) -> SchedulerStats {
        self.control.scheduler.stats()
    }

    fn fill_ready(&mut self) {
        let available = self.job_limit - self.jobs.len();
        let ready = self.control.scheduler.stats().ready_scopes;
        for _ in 0..available.min(ready) {
            let scheduler = self.control.scheduler.clone();
            self.jobs.push(Box::pin(async move {
                let Some(worker) = scheduler.next().await.map_err(JobError::Admission)? else {
                    return Ok(None);
                };
                let binding = worker.binding().clone();
                let settlement = worker.run().await.map_err(JobError::Execution)?;
                Ok(Some(SessionCompletion { binding, settlement }))
            }));
        }
    }

    fn retain_shutdown_error(&mut self, error: SessionHostError) {
        self.shutdown_failed = true;
        if self.shutdown_error.is_none() {
            self.shutdown_error = Some(error);
        }
    }
}

impl<T: HttpTransport + Clone + 'static> Drop for SessionHost<T> {
    fn drop(&mut self) {
        self.control.closed.set(true);
        for registered in self.control.sessions.borrow().values() {
            let _ = self.control.scheduler.stop(&registered.scope);
        }
        self.jobs.clear();
    }
}

/// Intake and observation capability whose drop never cancels session work.
pub struct SessionClient<T: HttpTransport + Clone + 'static> {
    binding: WorkerBinding,
    scope: RegisteredScope,
    control: Weak<Control<T>>,
}

impl<T: HttpTransport + Clone + 'static> SessionClient<T> {
    /// The session identity admitted by this client's host registration.
    #[must_use]
    pub fn session_id(&self) -> &SessionId {
        &self.binding.session
    }

    /// Acknowledges durable intake before attempting an independent ready hint.
    pub async fn enqueue(
        &self,
        id: JournalInputId,
        text: &str,
        images: &[PromptImage],
    ) -> Result<AcceptedInput, SessionHostError> {
        let control = self.control()?;
        let _operation = control.admit_operation(&self.binding.session, &self.scope)?;
        let inbox = control.inbox(&self.binding.session, &self.scope)?;
        let input = inbox.enqueue(id, text, images).await?;
        let scheduling = if control.closed.get() {
            Err(SchedulerError::Unavailable)
        } else {
            control.scheduler.notify(&self.scope, input.clone())
        };
        control.ready.wake();
        Ok(AcceptedInput { input, scheduling })
    }

    /// Reads acknowledged history without activating or consuming queued work.
    pub async fn reconnect(&self) -> Result<JournalState, SessionHostError> {
        let control = self.control()?;
        let _operation = control.admit_operation(&self.binding.session, &self.scope)?;
        let inbox = control.inbox(&self.binding.session, &self.scope)?;
        Ok(inbox.reconnect().await?)
    }

    /// Replays committed observations without changing execution ownership.
    pub async fn events_after(
        &self,
        after: Option<&DurableEventCursor>,
        limit: ReplayLimit,
    ) -> Result<DurableEventPage, SessionHostError> {
        let control = self.control()?;
        let _operation = control.admit_operation(&self.binding.session, &self.scope)?;
        let inbox = control.inbox(&self.binding.session, &self.scope)?;
        Ok(inbox.events_after(&self.binding.session, after, limit).await?)
    }

    fn control(&self) -> Result<Rc<Control<T>>, SessionHostError> {
        let control = self.control.upgrade().ok_or(SessionHostError::Unavailable)?;
        control.ensure_open()?;
        Ok(control)
    }
}

struct Control<T: HttpTransport + Clone + 'static> {
    scheduler: Rc<WorkerScheduler<T>>,
    sessions: RefCell<BTreeMap<SessionId, Registration>>,
    closed: Cell<bool>,
    ready: AtomicWaker,
}

impl<T: HttpTransport + Clone + 'static> Control<T> {
    fn admit_operation(
        &self,
        session: &SessionId,
        scope: &RegisteredScope,
    ) -> Result<RegistrationOperation<T>, SessionHostError> {
        self.ensure_open()?;
        let sessions = self.sessions.borrow();
        let registered = sessions
            .get(session)
            .filter(|registered| registered.scope.same_registration(scope))
            .ok_or(SessionHostError::Unregistered)?;
        Ok(self.scheduler.admit_operation(&registered.scope)?)
    }

    fn inbox(&self, session: &SessionId, scope: &RegisteredScope) -> Result<WorkerInbox, SessionHostError> {
        self.ensure_open()?;
        let sessions = self.sessions.borrow();
        let registered = sessions
            .get(session)
            .filter(|registered| registered.scope.same_registration(scope))
            .ok_or(SessionHostError::Unregistered)?;
        Ok(registered.inbox.clone())
    }

    fn subscription_inbox(
        &self,
        session: &SessionId,
        scope: &RegisteredScope,
        producer: ProducerId,
        generation: ProducerGeneration,
    ) -> Result<SubscriptionInbox, SessionHostError> {
        self.ensure_open()?;
        let sessions = self.sessions.borrow();
        let registered = sessions
            .get(session)
            .filter(|registered| registered.scope.same_registration(scope))
            .ok_or(SessionHostError::Unregistered)?;
        Ok(SubscriptionInbox::new(
            registered.store.clone(),
            registered.binding.journal.clone(),
            producer,
            generation,
        ))
    }

    fn ensure_open(&self) -> Result<(), SessionHostError> {
        if self.closed.get() {
            Err(SessionHostError::Unavailable)
        } else {
            Ok(())
        }
    }
}

struct Registration {
    binding: WorkerBinding,
    inbox: WorkerInbox,
    scope: RegisteredScope,
    store: Arc<dyn HandoffStore>,
}

enum JobError {
    Admission(SchedulerError),
    Execution(SchedulerError),
}

type HostJob = LocalBoxFuture<'static, Result<Option<SessionCompletion>, JobError>>;
