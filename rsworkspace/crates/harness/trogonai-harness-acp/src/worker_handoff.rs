//! Claimed, deadline-bounded embedding workers over the portable journal.

use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::{Either, select};
use trogonai_harness_agent::portable_journal::{
    InputKind, Journal, JournalError, JournalEvent, JournalInput, JournalInputId, JournalState,
};
use trogonai_harness_host::clock::{Clock, Timer};
use trogonai_harness_host::handoff::{
    ClaimAccess, ClaimRequest, HandoffError, HandoffStore, RecoveryTarget, Settlement, WorkerClaim,
};
use trogonai_harness_host::http::HttpTransport;
use trogonai_harness_host::journal::{
    JournalCursor, JournalId, JournalLoad, JournalStore, JournalStoreError, LoadBounds,
};
use trogonai_harness_types::UnixMillis;

use crate::embedding::{Disposition, PromptImage, SessionRuntime};
use trogonai_harness_contracts::provider::ProviderError;

/// The enqueue phase that refused an identified prompt, retaining its original cause.
#[derive(Debug, thiserror::Error)]
pub enum InboxEnqueueError {
    /// Prompt encoding or an identified retry was refused.
    #[error("queue input admission failed: {0}")]
    Input(#[source] JournalError),
    /// Loading or decoding retained journal state failed.
    #[error("retained queue state could not be loaded: {0}")]
    RetainedState(#[source] JournalError),
    /// Validation or persistence of the new input failed.
    #[error("queue input append failed: {0}")]
    Append(#[source] JournalError),
}

impl InboxEnqueueError {
    fn into_journal_error(self) -> JournalError {
        match self {
            Self::Input(error) | Self::RetainedState(error) | Self::Append(error) => error,
        }
    }
}

/// A durable queue receiver independent of any worker's execution authority.
#[derive(Clone)]
pub struct WorkerInbox {
    store: Arc<dyn HandoffStore>,
    id: JournalId,
}

impl WorkerInbox {
    /// Keeps queue intake available while workers are stopped or expired.
    #[must_use]
    pub fn new(store: Arc<dyn HandoffStore>, id: JournalId) -> Self {
        Self { store, id }
    }

    /// Acknowledges an identified prompt only after durable journal acceptance.
    /// Use [`Self::enqueue_with_provenance`] to retain the failure phase.
    pub async fn enqueue(
        &self,
        id: JournalInputId,
        text: &str,
        images: &[PromptImage],
    ) -> Result<JournalInputId, JournalError> {
        self.enqueue_with_provenance(id, text, images)
            .await
            .map_err(InboxEnqueueError::into_journal_error)
    }

    /// Acknowledges input while preserving the failure phase from its actual journal operation.
    pub async fn enqueue_with_provenance(
        &self,
        id: JournalInputId,
        text: &str,
        images: &[PromptImage],
    ) -> Result<JournalInputId, InboxEnqueueError> {
        let input = JournalInput {
            id,
            operation: None,
            kind: InputKind::FollowUp,
            text: serde_json::to_string(&crate::session_journal::prompt_blocks(text, images))
                .map_err(|_| InboxEnqueueError::Input(JournalError::Invalid))?,
        };
        let mut journal = Journal::open(self.store.clone(), self.id.clone())
            .await
            .map_err(InboxEnqueueError::RetainedState)?;
        if let Some(existing) = journal
            .state()
            .inputs()
            .iter()
            .find(|existing| existing.input.id == input.id)
        {
            return if existing.input == input {
                Ok(input.id)
            } else {
                Err(InboxEnqueueError::Input(JournalError::Invalid))
            };
        }
        journal
            .append(JournalEvent::InputAccepted(input.clone()))
            .await
            .map_err(InboxEnqueueError::Append)?;
        Ok(input.id)
    }

    /// Reconnects to the complete acknowledged, model-ordered history and open turn.
    pub async fn reconnect(&self) -> Result<JournalState, JournalError> {
        Ok(Journal::open(self.store.clone(), self.id.clone())
            .await?
            .state()
            .clone())
    }

    /// Replays bounded source observations from the acknowledged committed prefix.
    pub async fn events_after(
        &self,
        session_id: &trogonai_harness_types::SessionId,
        after: Option<&crate::durable_event_replay::DurableEventCursor>,
        limit: crate::durable_event_replay::ReplayLimit,
    ) -> Result<crate::durable_event_replay::DurableEventPage, crate::durable_event_replay::ReplayError> {
        crate::durable_event_replay::project(&self.id, session_id, &self.reconnect().await?, after, limit)
    }
}

/// Current host-confirmed execution owner and its claimed journal capability.
#[derive(Clone)]
pub struct WorkerAuthority {
    pub(crate) store: Arc<dyn HandoffStore>,
    pub(crate) claim: WorkerClaim,
}

impl WorkerAuthority {
    /// Refuses a caller-created or obsolete receipt before exposing claimed storage.
    pub fn new(store: Arc<dyn HandoffStore>, claim: WorkerClaim) -> Result<Self, HandoffError> {
        store.check(&claim)?;
        Ok(Self { store, claim })
    }

    /// Whether this authority is the given claim on the given store instance.
    ///
    /// Store identity is by pointer: two stores holding equal claims are still
    /// different authorities.
    pub(crate) fn is(&self, store: &Arc<dyn HandoffStore>, claim: &WorkerClaim) -> bool {
        &self.claim == claim && Arc::ptr_eq(&self.store, store)
    }

    /// Rechecks current host execution authority at an effect boundary.
    pub fn check(&self) -> Result<(), HandoffError> {
        self.store.check(&self.claim)
    }

    pub(crate) fn journal_check(&self) -> Result<(), JournalError> {
        self.check().map_err(|error| match error {
            HandoffError::Storage(error) => error.into(),
            _ => JournalStoreError::Fenced.into(),
        })
    }
}

#[async_trait]
impl JournalStore for WorkerAuthority {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        if id != self.claim.journal_id() {
            return Err(JournalStoreError::Invalid);
        }
        let load = self
            .store
            .load_claimed(&self.claim, ClaimAccess::Journal, bounds)
            .await
            .map_err(|error| match error {
                HandoffError::Storage(error) => error,
                _ => JournalStoreError::Fenced,
            })?;
        if load.cursor.epoch != self.claim.epoch() {
            return Err(JournalStoreError::Fenced);
        }
        Ok(load)
    }

    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        if id != self.claim.journal_id() {
            return Err(JournalStoreError::Invalid);
        }
        self.store.append_claimed(&self.claim, expected, event).await
    }

    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        if id != self.claim.journal_id() {
            return Err(JournalStoreError::Invalid);
        }
        self.store.checkpoint_claimed(&self.claim, expected, snapshot).await
    }

    async fn put_blob(
        &self,
        id: &JournalId,
        digest: &trogonai_harness_types::hash::ContentHash,
        bytes: &[u8],
    ) -> Result<(), JournalStoreError> {
        if id != self.claim.journal_id() {
            return Err(JournalStoreError::Invalid);
        }
        self.store
            .check_journal(&self.claim)
            .map_err(|_| JournalStoreError::Fenced)?;
        self.store.put_blob(id, digest, bytes).await
    }

    async fn get_blob(
        &self,
        id: &JournalId,
        digest: &trogonai_harness_types::hash::ContentHash,
    ) -> Result<Option<Vec<u8>>, JournalStoreError> {
        if id != self.claim.journal_id() {
            return Err(JournalStoreError::Invalid);
        }
        self.store.get_blob(id, digest).await
    }
}

/// Why a bounded worker could not acquire or finish its work.
#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    /// The host refused or lost execution authority.
    #[error(transparent)]
    Handoff(#[from] HandoffError),
    /// Durable progress could not be opened or acknowledged.
    #[error(transparent)]
    Journal(#[from] JournalError),
    /// This claim already has a running turn.
    #[error("worker turn already running")]
    Busy,
    /// The embedding refused this turn before execution.
    #[error("worker turn admission failed: {0}")]
    Admission(String),
}

/// A worker future with a durable terminal or recovery settlement.
pub type WorkerTask = Pin<Box<dyn std::future::Future<Output = Result<Settlement, WorkerError>>>>;

/// One confirmed claim running at most one embedded turn.
pub struct WorkerSession<T> {
    runtime: SessionRuntime<T>,
    authority: WorkerAuthority,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    running: std::rc::Rc<std::cell::Cell<bool>>,
}

impl<T: HttpTransport + Clone + 'static> WorkerSession<T> {
    /// Claims and fences its predecessor before restoring or dispatching work.
    pub async fn claim(
        runtime: SessionRuntime<T>,
        store: Arc<dyn HandoffStore>,
        request: ClaimRequest,
    ) -> Result<Self, WorkerError> {
        let claim = match store.claim(request.clone()).await {
            Err(HandoffError::RecoveryExhausted) => {
                let claim = store.claim_terminal(request).await?;
                let authority = WorkerAuthority {
                    store: store.clone(),
                    claim: claim.clone(),
                };
                if store.settlement(&claim).await?.is_none() {
                    terminalize(&authority, None).await?;
                    store.settle(&claim, Settlement::Failed).await?;
                }
                claim
            }
            result => result?,
        };
        let authority = WorkerAuthority { store, claim };
        let settled = authority.store.settlement(&authority.claim).await?.is_some();
        let cleanup = authority.store.bound_recovery_target(&authority.claim).await?.is_some();
        if !settled {
            authority.store.check_journal(&authority.claim)?;
            if !cleanup {
                authority.check()?;
            }
        }
        let (clock, timer) = runtime.worker_clock().await;
        let reused = !settled && runtime.reuse_confirmed_worker(&authority).await?;
        if !reused {
            runtime.bind_worker(authority.clone()).await;
        }
        if !settled {
            if !reused {
                runtime
                    .attach_journal(Arc::new(authority.clone()), authority.claim.journal_id().clone())
                    .await?;
            }
            if !cleanup {
                authority.check()?;
            }
        }
        Ok(Self {
            runtime,
            authority,
            clock,
            timer,
            running: std::rc::Rc::default(),
        })
    }

    /// The confirmed receipt, retained for predecessor comparisons and retries.
    #[must_use]
    pub fn claim_receipt(&self) -> &WorkerClaim {
        &self.authority.claim
    }

    /// The actual runtime session bound to this claimed worker.
    #[must_use]
    pub fn session_id(&self) -> &trogonai_harness_types::SessionId {
        self.runtime.id()
    }

    /// Installs an event consumer whose publication is fenced with this claim.
    pub async fn observe(&self, observer: std::rc::Rc<dyn trogonai_harness_output::session_event::SessionObserver>) {
        self.runtime.observe(observer).await;
    }

    /// Returns durable settlement before consulting a runtime or model stream.
    pub async fn settlement(&self) -> Result<Option<Settlement>, HandoffError> {
        self.authority.store.settlement(&self.authority.claim).await
    }

    /// Runs the retained open turn or oldest pending prompt within this claim.
    pub async fn run(&self) -> Result<WorkerTask, WorkerError> {
        if let Some(settlement) = self.settlement().await? {
            return Ok(Box::pin(async move { Ok(settlement) }));
        }
        if self.running.replace(true) {
            return Err(WorkerError::Busy);
        }
        let admission = WorkerRunGuard(self.running.clone());
        if self
            .authority
            .store
            .bound_recovery_target(&self.authority.claim)
            .await?
            .is_some()
        {
            terminalize(&self.authority, None).await?;
            self.authority
                .store
                .settle(&self.authority.claim, Settlement::Failed)
                .await?;
            return Ok(Box::pin(async { Ok(Settlement::Failed) }));
        }
        self.authority.check()?;
        self.authority
            .store
            .start(&self.authority.claim)
            .await
            .map_err(|error| {
                if error == HandoffError::AlreadyRunning {
                    WorkerError::Busy
                } else {
                    error.into()
                }
            })?;
        let state = self.runtime.journal_state().await.ok_or(JournalError::Invalid)?;
        let selected_input = if state.open_turn().is_none() {
            state
                .pending_inputs()
                .find(|input| input.input.kind == InputKind::FollowUp)
                .map(|input| input.input.id.clone())
        } else {
            None
        };
        let request = format!("worker/{}", self.authority.claim.epoch().get());
        let (receipt, task) = if state.open_turn().is_some() {
            self.runtime.resume(&request).await
        } else if let Some(input) = state
            .pending_inputs()
            .find(|input| input.input.kind == InputKind::FollowUp)
        {
            self.runtime.run_pending(&request, &input.input.id).await
        } else {
            self.authority
                .store
                .settle(&self.authority.claim, Settlement::Completed)
                .await?;
            return Ok(Box::pin(async { Ok(Settlement::Completed) }));
        };
        let Some(mut task) = task else {
            terminalize(&self.authority, selected_input.as_ref()).await?;
            self.authority
                .store
                .settle(&self.authority.claim, Settlement::Failed)
                .await?;
            return Err(WorkerError::Admission(
                receipt.message.unwrap_or_else(|| "turn refused".to_owned()),
            ));
        };
        let authority = self.authority.clone();
        let cancel = self.runtime.cancellation_handle();
        let clock = self.clock.clone();
        let timer = self.timer.clone();
        let receipt = self.runtime.worker_result_reader(request);
        let failed = self.runtime.worker_failed_reader();
        Ok(Box::pin(async move {
            let _admission = admission;
            let guarded = Box::pin(futures_util::future::poll_fn(|cx| {
                if let Err(error) = authority.check() {
                    return Poll::Ready(Err(error));
                }
                match task.as_mut().poll(cx) {
                    Poll::Ready(()) => Poll::Ready(authority.check()),
                    Poll::Pending => Poll::Pending,
                }
            }));
            let revoked = Box::pin(async {
                let deadline = async {
                    loop {
                        let now = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(i64::MAX));
                        let remaining = authority.claim.deadline().as_millis().saturating_sub(now.as_millis());
                        if remaining <= 0 {
                            break;
                        }
                        timer.sleep(Duration::from_millis(remaining as u64)).await;
                    }
                };
                let _ = select(Box::pin(deadline), Box::pin(authority.store.revoked(&authority.claim))).await;
            });
            let result = match select(guarded, revoked).await {
                Either::Left((Ok(()), _)) => {
                    if receipt().disposition == Disposition::Rejected || failed() {
                        Settlement::Failed
                    } else {
                        Settlement::Completed
                    }
                }
                Either::Left((Err(HandoffError::Deadline), _)) => {
                    cancel.cancel();
                    Settlement::Cutoff
                }
                Either::Right(_) => {
                    cancel.cancel();
                    match authority.check() {
                        Err(HandoffError::Deadline) => Settlement::Cutoff,
                        Err(error) => return Err(error.into()),
                        Ok(()) => return Err(HandoffError::Invalid.into()),
                    }
                }
                Either::Left((Err(error), _)) => {
                    cancel.cancel();
                    return Err(error.into());
                }
            };
            drop(task);
            if result == Settlement::Failed {
                terminalize(&authority, selected_input.as_ref()).await?;
            }
            authority.store.settle(&authority.claim, result).await?;
            Ok(result)
        }))
    }

    /// Cancels current execution and durably records a recoverable engine stop.
    pub async fn engine_stop(&self) -> Result<(), HandoffError> {
        self.runtime.cancellation_handle().cancel();
        self.authority
            .store
            .settle(&self.authority.claim, Settlement::EngineStopped)
            .await
    }
}

pub(crate) fn guard_provider(
    provider: Arc<dyn trogonai_harness_contracts::provider::StreamProvider>,
    authority: WorkerAuthority,
) -> Arc<dyn trogonai_harness_contracts::provider::StreamProvider> {
    Arc::new(ClaimedProvider { provider, authority })
}

struct ClaimedProvider {
    provider: Arc<dyn trogonai_harness_contracts::provider::StreamProvider>,
    authority: WorkerAuthority,
}

#[async_trait]
impl trogonai_harness_contracts::provider::StreamProvider for ClaimedProvider {
    fn host_binding(&self) -> Option<trogonai_harness_contracts::provider::HostProviderBinding> {
        self.provider.host_binding()
    }

    async fn stream(
        &self,
        request: trogonai_harness_contracts::provider::ProviderRequest,
    ) -> Result<trogonai_harness_contracts::provider::EventStream, trogonai_harness_contracts::provider::ProviderError>
    {
        self.authority.check().map_err(|_| ProviderError::Cancelled)?;
        let mut opening = self.provider.stream(request);
        let mut stream = futures_util::future::poll_fn(|cx| {
            if self.authority.check().is_err() {
                return Poll::Ready(Err(ProviderError::Cancelled));
            }
            let result = opening.as_mut().poll(cx);
            if self.authority.check().is_err() {
                return Poll::Ready(Err(ProviderError::Cancelled));
            }
            result
        })
        .await?;
        let authority = self.authority.clone();
        Ok(Box::pin(futures_util::stream::poll_fn(move |cx| {
            if authority.check().is_err() {
                return Poll::Ready(None);
            }
            let result = stream.as_mut().poll_next(cx);
            if authority.check().is_err() {
                return Poll::Ready(None);
            }
            result
        })))
    }

    async fn models(
        &self,
    ) -> Result<Vec<trogonai_harness_types::ModelId>, trogonai_harness_contracts::provider::ProviderError> {
        self.authority
            .check()
            .map_err(|_| trogonai_harness_contracts::provider::ProviderError::Cancelled)?;
        let models = self.provider.models().await?;
        self.authority
            .check()
            .map_err(|_| trogonai_harness_contracts::provider::ProviderError::Cancelled)?;
        Ok(models)
    }
}

struct WorkerRunGuard(std::rc::Rc<std::cell::Cell<bool>>);

impl Drop for WorkerRunGuard {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

async fn terminalize(authority: &WorkerAuthority, selected: Option<&JournalInputId>) -> Result<(), JournalError> {
    let mut journal = Journal::open(Arc::new(authority.clone()), authority.claim.journal_id().clone()).await?;
    let proposed_input = if journal.state().open_turn().is_none() {
        selected.cloned().or_else(|| {
            journal
                .state()
                .pending_inputs()
                .find(|input| input.input.kind == InputKind::FollowUp)
                .map(|input| input.input.id.clone())
        })
    } else {
        None
    };
    let target = authority
        .store
        .recovery_target(
            &authority.claim,
            RecoveryTarget {
                turn_id: journal.state().turn_id(),
                input: proposed_input
                    .as_ref()
                    .map(|id| JournalId::new(id.as_str()))
                    .transpose()?,
            },
        )
        .await
        .map_err(|error| match error {
            HandoffError::Storage(error) => JournalError::Store(error),
            _ => JournalError::Store(JournalStoreError::Fenced),
        })?;
    if target.turn_id != journal.state().turn_id() {
        return Ok(());
    }
    if let Some(open) = journal.state().open_turn() {
        let checkpoint = open.resume_checkpoint();
        let mut turn = trogonai_harness_types::history::InterruptedHistoryTurn::cancelled(checkpoint.user);
        turn.assistant = checkpoint
            .assistant_source
            .as_str()
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        turn.terminal_reason = trogonai_harness_types::history::InterruptedTerminalReason::Failed;
        turn.execution = checkpoint.execution;
        journal
            .append_merging_inputs(JournalEvent::TurnCommitted(
                trogonai_harness_types::history::HistoryTurn::Interrupted(Box::new(turn)),
            ))
            .await?;
    } else {
        let input = target.input.map(|id| JournalInputId::new(id.as_str())).transpose()?;
        if let Some(id) = input.filter(|id| journal.state().pending_inputs().any(|input| input.input.id == *id)) {
            journal.append_merging_inputs(JournalEvent::InputWithdrawn(id)).await?;
        }
    }
    Ok(())
}
