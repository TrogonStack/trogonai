//! Host-issued bounded journal bindings for the additive durable embedding world.

use std::collections::BTreeMap;
use std::future::Future;
use std::num::NonZeroU64;
use std::sync::Arc;

use trogonai_harness_acp::worker_handoff::WorkerAuthority;
use trogonai_harness_agent::external_work::DispatchState;
use trogonai_harness_agent::portable_journal::{Journal, JournalError, JournalEvent, MAX_EVENT_BYTES};
use trogonai_harness_host::handoff::{ClaimAccess, HandoffError, HandoffStore, Settlement, WorkerClaim};
use trogonai_harness_host::journal::{
    JournalCursor, JournalEpoch, JournalId, JournalSequence, JournalStoreError, LoadBounds, MAX_LOAD_BYTES,
};
use trogonai_harness_types::{ContentHash, SessionId, UnixMillis};
use wasmtime::component::{Accessor, HasSelf, Resource};

use crate::core::trogonstack::trogonai::host_tools::ToolError;
use crate::durable_embed::trogonstack::trogonai::durable_journal_v1 as wit;
use crate::{HostPolicy, HostState, StoreScope};
use trogonai_harness_host::claim_guard::{ClaimWait, GuardError, retain_current};

mod constants;

use constants::CLAIM_SAMPLE;

/// A host-selected store, namespace and current claim. Wire names confer no authority.
#[derive(Clone)]
pub struct JournalGrant {
    store: Arc<dyn HandoffStore>,
    scope: StoreScope,
    session: SessionId,
    journal: JournalId,
    claim: WorkerClaim,
    wait_context: Option<JournalTiming>,
}

impl JournalGrant {
    /// Retains the actual admitted store rather than copying a live guest capability.
    pub fn new(
        store: Arc<dyn HandoffStore>,
        scope: StoreScope,
        session: SessionId,
        journal: JournalId,
        claim: WorkerClaim,
    ) -> Result<Self, wit::BindingError> {
        if claim.journal_id() != &journal || !claim.can_execute() {
            return Err(wit::BindingError::Denied);
        }
        store.check(&claim).map_err(binding_error)?;
        Ok(Self {
            store,
            scope,
            session,
            journal,
            claim,
            wait_context: None,
        })
    }

    /// Attaches the exact clock and timer used to construct the admitted backend.
    #[must_use]
    pub fn with_wait_context(
        mut self,
        clock: Arc<dyn trogonai_harness_host::Clock>,
        timer: Arc<dyn trogonai_harness_host::Timer>,
    ) -> Self {
        self.wait_context = Some(JournalTiming { clock, timer });
        self
    }

    /// Whether the admitted clock has reached the claim's deadline, which no store has to announce.
    fn expired(&self) -> bool {
        self.wait_context.as_ref().is_some_and(|timing| {
            UnixMillis::from_system_time(timing.clock.now()).is_none_or(|now| now >= self.claim.deadline())
        })
    }

    /// Refuses a grant outside this host's scope or policy, without asking the store.
    fn admit(&self, state: &HostState) -> Result<(), wit::BindingError> {
        if self.scope != state.store_scope || self.journal != *self.claim.journal_id() {
            return Err(wit::BindingError::Denied);
        }
        state.policy.session_access().map_err(|_| wit::BindingError::Denied)
    }

    fn check(&self, state: &HostState) -> Result<(), wit::BindingError> {
        self.admit(state)?;
        self.store.check(&self.claim).map_err(binding_error)
    }
}

#[derive(Clone)]
struct JournalTiming {
    clock: Arc<dyn trogonai_harness_host::Clock>,
    timer: Arc<dyn trogonai_harness_host::Timer>,
}

pub(crate) struct ToolCompletion {
    grant: JournalGrant,
    timing: JournalTiming,
    policy: Arc<dyn HostPolicy>,
}

impl ToolCompletion {
    pub(crate) async fn retain<F: Future>(
        self,
        invocation: &crate::Invocation,
        authority: &crate::CapabilityAuthority,
        completed: F,
    ) -> Result<F::Output, crate::core::trogonstack::trogonai::host_tools::ToolError> {
        let wait = ClaimWait {
            clock: self.timing.clock,
            timer: self.timing.timer,
            cancel: invocation.cancel_token(),
        };
        let stopped = async {
            let live = async {
                loop {
                    if let Err(error) = invocation.ensure_live(authority) {
                        return crate::invocation_tool_error(error);
                    }
                    if self.policy.session_access().is_err() {
                        return ToolError::Denied;
                    }
                    let remaining = match invocation.remaining_deadline(authority) {
                        Ok(remaining) => remaining,
                        Err(error) => return crate::invocation_tool_error(error),
                    };
                    let sample = std::time::Duration::from_millis(1);
                    wait.timer
                        .sleep(remaining.map_or(sample, |remaining| remaining.min(sample)))
                        .await;
                }
            };
            match futures_util::future::select(Box::pin(wait.cancel.cancelled()), Box::pin(live)).await {
                futures_util::future::Either::Left(_) => ToolError::Cancelled,
                futures_util::future::Either::Right((error, _)) => error,
            }
        };
        let retained = retain_current(self.grant.store.as_ref(), &self.grant.claim, &wait, completed);
        let result = match futures_util::future::select(Box::pin(stopped), Box::pin(retained)).await {
            futures_util::future::Either::Left((error, _)) => return Err(error),
            futures_util::future::Either::Right((result, _)) => result.map_err(|error| match error {
                GuardError::Cancelled => ToolError::Cancelled,
                GuardError::Authority(HandoffError::Deadline) => ToolError::Deadline,
                GuardError::Authority(
                    HandoffError::Fenced | HandoffError::RecoveryRequired | HandoffError::RecoveryExhausted,
                ) => ToolError::Denied,
                GuardError::Authority(HandoffError::Unsupported) => ToolError::Unavailable,
                GuardError::Authority(_) => ToolError::Failed,
            })?,
        };
        invocation
            .ensure_live(authority)
            .map_err(crate::invocation_tool_error)?;
        self.policy.session_access().map_err(|_| ToolError::Denied)?;
        Ok(result)
    }
}

#[derive(Default)]
pub(crate) struct JournalBindings {
    grants: BTreeMap<SessionId, JournalGrant>,
    resources: BTreeMap<u32, JournalGrant>,
    next: u32,
}

impl HostState {
    pub(crate) fn claimed_tool_completion(
        &self,
        session: &SessionId,
    ) -> Result<Option<ToolCompletion>, crate::core::trogonstack::trogonai::host_tools::ToolError> {
        let Some(grant) = self.durable_journal.grants.get(session) else {
            return Ok(None);
        };
        current_scope(grant, self).map_err(|_| ToolError::Denied)?;
        let timing = grant.wait_context.clone().ok_or(ToolError::Unavailable)?;
        Ok(Some(ToolCompletion {
            grant: grant.clone(),
            timing,
            policy: self.policy.clone(),
        }))
    }

    /// Installs an already admitted canonical binding; the guest cannot install one.
    pub fn grant_durable_journal(&mut self, grant: JournalGrant) -> Result<(), wit::BindingError> {
        grant.check(self)?;
        if self.durable_journal.grants.len() >= 128 || self.durable_journal.grants.contains_key(&grant.session) {
            return Err(wit::BindingError::Denied);
        }
        self.durable_journal.grants.insert(grant.session.clone(), grant);
        Ok(())
    }
}

impl wit::Host for HostState {
    fn open(&mut self, session_id: String) -> Result<Resource<wit::Binding>, wit::BindingError> {
        let session = SessionId::new(session_id).map_err(|_| wit::BindingError::Denied)?;
        let grant = self
            .durable_journal
            .grants
            .get(&session)
            .ok_or(wit::BindingError::Denied)?
            .clone();
        grant.check(self)?;
        if self.durable_journal.resources.len() >= 128 {
            return Err(wit::BindingError::Denied);
        }
        let id = self.durable_journal.next;
        self.durable_journal.next = id.checked_add(1).ok_or(wit::BindingError::Denied)?;
        self.durable_journal.resources.insert(id, grant);
        Ok(Resource::new_own(id))
    }
}

fn admission_scope(grant: &JournalGrant, state: &HostState) -> Result<(), wit::AdmissionError> {
    if grant.scope != state.store_scope || grant.journal != *grant.claim.journal_id() {
        return Err(wit::AdmissionError::Denied);
    }
    state.policy.session_access().map_err(|_| wit::AdmissionError::Denied)
}

/// A store that could not decide says nothing about the claim, so it is never reported as stale.
fn binding_error(error: HandoffError) -> wit::BindingError {
    match error {
        HandoffError::Storage(JournalStoreError::Unavailable) => wit::BindingError::Unavailable,
        _ => wit::BindingError::Stale,
    }
}

fn admission_error(error: HandoffError) -> wit::AdmissionError {
    match error {
        HandoffError::Unsupported => wit::AdmissionError::Unsupported,
        HandoffError::Storage(JournalStoreError::Unavailable) => wit::AdmissionError::Unavailable,
        HandoffError::Fenced
        | HandoffError::Deadline
        | HandoffError::RecoveryRequired
        | HandoffError::RecoveryExhausted
        | HandoffError::Storage(JournalStoreError::Fenced) => wit::AdmissionError::Stale,
        _ => wit::AdmissionError::Denied,
    }
}

impl wit::HostWithStore<HostState> for HasSelf<HostState> {
    fn open_confirmed(
        accessor: &Accessor<HostState, Self>,
        session_id: String,
    ) -> impl Future<Output = Result<wit::ConfirmedBinding, wit::AdmissionError>> + Send {
        let grant = accessor.with(|mut access| {
            let state = access.get();
            let session = SessionId::new(session_id).map_err(|_| wit::AdmissionError::Denied)?;
            let grant = state
                .durable_journal
                .grants
                .get(&session)
                .ok_or(wit::AdmissionError::Denied)?
                .clone();
            admission_scope(&grant, state)?;
            Ok(grant)
        });
        async move {
            let grant = grant?;
            grant
                .store
                .confirm_claim(&grant.claim, ClaimAccess::Execution)
                .await
                .map_err(admission_error)?;
            accessor.with(|mut access| {
                let state = access.get();
                admission_scope(&grant, state)?;
                if state.durable_journal.resources.len() >= 128 {
                    return Err(wit::AdmissionError::Denied);
                }
                let id = state.durable_journal.next;
                let next = id.checked_add(1).ok_or(wit::AdmissionError::Denied)?;
                let info = wit::BindingInfo {
                    session_id: grant.session.as_str().to_owned(),
                    journal_id: grant.journal.as_str().to_owned(),
                    worker_id: grant.claim.worker().as_str().to_owned(),
                    epoch: grant.claim.epoch().get(),
                    predecessor: grant.claim.predecessor().map(JournalEpoch::get),
                    deadline_ms: grant.claim.deadline().as_millis(),
                    recovery_limit: grant.claim.recovery_limit().get() as u32,
                };
                state.durable_journal.next = next;
                state.durable_journal.resources.insert(id, grant);
                Ok(wit::ConfirmedBinding {
                    binding: Resource::new_own(id),
                    info,
                })
            })
        }
    }
}

fn current_error(error: HandoffError) -> wit::AuthorityError {
    match error {
        HandoffError::Unsupported => wit::AuthorityError::Unsupported,
        HandoffError::Fenced | HandoffError::Storage(JournalStoreError::Fenced) => wit::AuthorityError::Fenced,
        HandoffError::Deadline => wit::AuthorityError::Deadline,
        HandoffError::RecoveryRequired => wit::AuthorityError::RecoveryRequired,
        HandoffError::RecoveryExhausted => wit::AuthorityError::RecoveryExhausted,
        HandoffError::AlreadyRunning => wit::AuthorityError::AlreadyRunning,
        HandoffError::Storage(JournalStoreError::Unavailable) => wit::AuthorityError::Unavailable,
        HandoffError::Storage(JournalStoreError::TooLarge) => wit::AuthorityError::TooLarge,
        _ => wit::AuthorityError::Invalid,
    }
}

fn current_scope(grant: &JournalGrant, state: &HostState) -> Result<(), wit::AuthorityError> {
    admission_scope(grant, state).map_err(|_| wit::AuthorityError::Denied)
}

fn claim_access(access: wit::ClaimAccess) -> ClaimAccess {
    match access {
        wit::ClaimAccess::Execution => ClaimAccess::Execution,
        wit::ClaimAccess::Journal => ClaimAccess::Journal,
    }
}

fn current_grant(
    accessor: &Accessor<HostState, HasSelf<HostState>>,
    resource: Resource<wit::Binding>,
) -> Result<JournalGrant, wit::AuthorityError> {
    accessor.with(|mut access| {
        let state = access.get();
        let grant = state
            .durable_journal
            .resources
            .get(&resource.rep())
            .ok_or(wit::AuthorityError::Denied)?
            .clone();
        current_scope(&grant, state)?;
        Ok(grant)
    })
}

impl wit::HostBinding for HostState {
    fn check_current(
        &mut self,
        resource: Resource<wit::Binding>,
        access: wit::ClaimAccess,
    ) -> Result<(), wit::AuthorityError> {
        let grant = self
            .durable_journal
            .resources
            .get(&resource.rep())
            .ok_or(wit::AuthorityError::Denied)?;
        current_scope(grant, self)?;
        match access {
            wit::ClaimAccess::Execution => grant.store.check(&grant.claim),
            wit::ClaimAccess::Journal => grant.store.check_journal(&grant.claim),
        }
        .map_err(current_error)
    }

    fn check(&mut self, resource: Resource<wit::Binding>) -> Result<(), wit::BindingError> {
        self.durable_journal
            .resources
            .get(&resource.rep())
            .ok_or(wit::BindingError::Denied)?
            .check(self)
    }

    fn info(&mut self, resource: Resource<wit::Binding>) -> Result<wit::BindingInfo, wit::BindingError> {
        let grant = self
            .durable_journal
            .resources
            .get(&resource.rep())
            .ok_or(wit::BindingError::Denied)?;
        grant.check(self)?;
        Ok(wit::BindingInfo {
            session_id: grant.session.as_str().to_owned(),
            journal_id: grant.journal.as_str().to_owned(),
            worker_id: grant.claim.worker().as_str().to_owned(),
            epoch: grant.claim.epoch().get(),
            predecessor: grant.claim.predecessor().map(JournalEpoch::get),
            deadline_ms: grant.claim.deadline().as_millis(),
            recovery_limit: grant.claim.recovery_limit().get() as u32,
        })
    }

    fn drop(&mut self, resource: Resource<wit::Binding>) -> wasmtime::Result<()> {
        self.durable_journal.resources.remove(&resource.rep());
        Ok(())
    }
}

struct Admitted {
    grant: JournalGrant,
    policy: Arc<dyn HostPolicy>,
}

impl Admitted {
    fn allowed(&self) -> Result<(), wit::BindingError> {
        self.policy.session_access().map_err(|_| wit::BindingError::Denied)
    }

    /// Waits for the store to decide the claim, where `check` gives up at once on a busy lock.
    async fn confirm(&self) -> Result<(), wit::BindingError> {
        self.allowed()?;
        self.grant
            .store
            .confirm_claim(&self.grant.claim, ClaimAccess::Execution)
            .await
            .map_err(binding_error)
    }

    async fn confirm_storage(&self) -> Result<(), wit::JournalError> {
        self.confirm().await.map_err(bound_error)
    }

    async fn journal(&self) -> Result<Journal, wit::BindingError> {
        self.allowed()?;
        let authority = WorkerAuthority::confirmed(self.grant.store.clone(), self.grant.claim.clone())
            .await
            .map_err(binding_error)?;
        Journal::open(Arc::new(authority), self.grant.journal.clone())
            .await
            .map_err(|error| match error {
                JournalError::Store(JournalStoreError::Unavailable) => wit::BindingError::Unavailable,
                _ => wit::BindingError::Unsupported,
            })
    }
}

fn admitted(
    accessor: &Accessor<HostState, HasSelf<HostState>>,
    resource: Resource<wit::Binding>,
) -> Result<Admitted, wit::BindingError> {
    accessor.with(|mut access| {
        let state = access.get();
        let grant = state
            .durable_journal
            .resources
            .get(&resource.rep())
            .ok_or(wit::BindingError::Denied)?
            .clone();
        grant.admit(state)?;
        Ok(Admitted {
            grant,
            policy: state.policy.clone(),
        })
    })
}

fn cursor(value: wit::Cursor) -> Result<JournalCursor, wit::JournalError> {
    Ok(JournalCursor {
        epoch: JournalEpoch::new(NonZeroU64::new(value.epoch).ok_or(wit::JournalError::Invalid)?),
        sequence: JournalSequence::new(value.sequence),
    })
}
fn wire_cursor(value: JournalCursor) -> wit::Cursor {
    wit::Cursor {
        epoch: value.epoch.get(),
        sequence: value.sequence.get(),
    }
}
fn storage_error(error: JournalStoreError) -> wit::JournalError {
    match error {
        JournalStoreError::Fenced => wit::JournalError::Fenced,
        JournalStoreError::ConflictingAppend => wit::JournalError::ConflictingAppend,
        JournalStoreError::Unavailable => wit::JournalError::Unavailable,
        JournalStoreError::TooLarge => wit::JournalError::TooLarge,
        JournalStoreError::Invalid => wit::JournalError::Invalid,
        JournalStoreError::BlobsUnsupported => wit::JournalError::BlobsUnsupported,
    }
}
fn bound_error(error: wit::BindingError) -> wit::JournalError {
    match error {
        wit::BindingError::Unavailable => wit::JournalError::Unavailable,
        wit::BindingError::Denied | wit::BindingError::Stale | wit::BindingError::Unsupported => {
            wit::JournalError::Fenced
        }
    }
}

impl wit::HostBindingWithStore<HostState> for HasSelf<HostState> {
    fn confirm_current(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<wit::Binding>,
        access: wit::ClaimAccess,
    ) -> impl Future<Output = Result<(), wit::AuthorityError>> + Send {
        let grant = current_grant(accessor, resource);
        async move {
            let grant = grant?;
            grant
                .store
                .confirm_claim(&grant.claim, claim_access(access))
                .await
                .map_err(current_error)?;
            accessor.with(|mut access| current_scope(&grant, access.get()))
        }
    }

    fn revoked(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<wit::Binding>,
    ) -> impl Future<Output = ()> + Send {
        let grant = current_grant(accessor, resource);
        async move {
            let Ok(grant) = grant else { return };
            let ended = async {
                while accessor.with(|mut access| current_scope(&grant, access.get())).is_ok() && !grant.expired() {
                    tokio::time::sleep(CLAIM_SAMPLE).await;
                }
            };
            futures_util::future::select(grant.store.revoked(&grant.claim), Box::pin(ended)).await;
        }
    }

    fn load_current(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<wit::Binding>,
        access: wit::ClaimAccess,
        max_bytes: u32,
        max_events: u32,
    ) -> impl Future<Output = Result<wit::JournalLoad, wit::AuthorityError>> + Send {
        let grant = current_grant(accessor, resource);
        async move {
            let grant = grant?;
            let bounds = LoadBounds::new(max_bytes as usize, max_events as usize)
                .map_err(|error| current_error(error.into()))?;
            let value = grant
                .store
                .load_claimed(&grant.claim, claim_access(access), bounds)
                .await
                .map_err(current_error)?;
            accessor.with(|mut access| current_scope(&grant, access.get()))?;
            if value.cursor.epoch != grant.claim.epoch() {
                return Err(wit::AuthorityError::Fenced);
            }
            Ok(wit::JournalLoad {
                cursor: wire_cursor(value.cursor),
                snapshot: value.snapshot,
                events: value.events,
            })
        }
    }

    fn load(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<wit::Binding>,
        max_bytes: u32,
        max_events: u32,
    ) -> impl Future<Output = Result<wit::JournalLoad, wit::JournalError>> + Send {
        let admitted = admitted(accessor, resource);
        async move {
            let admitted = admitted.map_err(bound_error)?;
            let bounds = LoadBounds::new(max_bytes as usize, max_events as usize).map_err(storage_error)?;
            let value = admitted
                .grant
                .store
                .load(&admitted.grant.journal, bounds)
                .await
                .map_err(storage_error)?;
            admitted.confirm_storage().await?;
            if value.cursor.epoch != admitted.grant.claim.epoch() {
                return Err(wit::JournalError::Fenced);
            }
            let bytes = value
                .events
                .iter()
                .try_fold(value.snapshot.as_ref().map_or(0usize, Vec::len), |total, event| {
                    total.checked_add(event.len())
                })
                .ok_or(wit::JournalError::TooLarge)?;
            if bytes > bounds.bytes() || value.events.len() > bounds.events() {
                return Err(wit::JournalError::TooLarge);
            }
            Ok(wit::JournalLoad {
                cursor: wire_cursor(value.cursor),
                snapshot: value.snapshot,
                events: value.events,
            })
        }
    }

    fn append(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<wit::Binding>,
        expected: wit::Cursor,
        event: Vec<u8>,
    ) -> impl Future<Output = Result<wit::Cursor, wit::JournalError>> + Send {
        let admitted = admitted(accessor, resource);
        async move {
            let admitted = admitted.map_err(bound_error)?;
            if event.is_empty() || event.len() > MAX_EVENT_BYTES {
                return Err(wit::JournalError::TooLarge);
            }
            let value = admitted
                .grant
                .store
                .append_claimed(&admitted.grant.claim, cursor(expected)?, &event)
                .await
                .map_err(storage_error)?;
            // The append decided the claim itself. Asking again could leave a stored event unacknowledged.
            admitted.allowed().map_err(bound_error)?;
            Ok(wire_cursor(value))
        }
    }

    fn checkpoint(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<wit::Binding>,
        expected: wit::Cursor,
        snapshot: Vec<u8>,
    ) -> impl Future<Output = Result<(), wit::JournalError>> + Send {
        let admitted = admitted(accessor, resource);
        async move {
            let admitted = admitted.map_err(bound_error)?;
            if snapshot.is_empty() || snapshot.len() > MAX_LOAD_BYTES {
                return Err(wit::JournalError::TooLarge);
            }
            admitted
                .grant
                .store
                .checkpoint_claimed(&admitted.grant.claim, cursor(expected)?, &snapshot)
                .await
                .map_err(storage_error)?;
            admitted.allowed().map_err(bound_error)
        }
    }

    fn put_blob(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<wit::Binding>,
        digest: String,
        bytes: Vec<u8>,
    ) -> impl Future<Output = Result<(), wit::JournalError>> + Send {
        let admitted = admitted(accessor, resource);
        async move {
            let admitted = admitted.map_err(bound_error)?;
            admitted.confirm_storage().await?;
            if bytes.len() > MAX_LOAD_BYTES {
                return Err(wit::JournalError::TooLarge);
            }
            let digest = ContentHash::parse(&digest).ok_or(wit::JournalError::Invalid)?;
            if ContentHash::of(&bytes) != digest {
                return Err(wit::JournalError::Invalid);
            }
            admitted
                .grant
                .store
                .put_blob(&admitted.grant.journal, &digest, &bytes)
                .await
                .map_err(storage_error)?;
            admitted.confirm_storage().await
        }
    }

    fn get_blob(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<wit::Binding>,
        digest: String,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, wit::JournalError>> + Send {
        let admitted = admitted(accessor, resource);
        async move {
            let admitted = admitted.map_err(bound_error)?;
            admitted.confirm_storage().await?;
            let digest = ContentHash::parse(&digest).ok_or(wit::JournalError::Invalid)?;
            let bytes = admitted
                .grant
                .store
                .get_blob(&admitted.grant.journal, &digest)
                .await
                .map_err(storage_error)?;
            admitted.confirm_storage().await?;
            if let Some(value) = &bytes {
                if value.len() > MAX_LOAD_BYTES {
                    return Err(wit::JournalError::TooLarge);
                }
                if ContentHash::of(value) != digest {
                    return Err(wit::JournalError::Invalid);
                }
            }
            Ok(bytes)
        }
    }

    fn start(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<wit::Binding>,
    ) -> impl Future<Output = Result<(), wit::BindingError>> + Send {
        let admitted = admitted(accessor, resource);
        async move {
            let admitted = admitted?;
            admitted.allowed()?;
            // The start decides the claim itself. Asking again could report a started claim as undecided.
            admitted
                .grant
                .store
                .start(&admitted.grant.claim)
                .await
                .map_err(binding_error)?;
            admitted.allowed()
        }
    }

    fn suspend(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<wit::Binding>,
    ) -> impl Future<Output = Result<wit::RetainedWork, wit::BindingError>> + Send {
        let admitted = admitted(accessor, resource);
        async move {
            let admitted = admitted?;
            let _suspension = accessor
                .with(|mut access| access.get().persistence_resources.try_suspend())
                .ok_or(wit::BindingError::Denied)?;
            let mut journal = admitted.journal().await?;
            let open = journal.state().open_turn().ok_or(wit::BindingError::Denied)?;
            let authority = &open.checkpoint().authority;
            if authority.credential_source.is_none() || authority.credential_identity.is_none() {
                return Err(wit::BindingError::Unsupported);
            }
            let calls = open.ambiguous_calls().cloned().collect::<Vec<_>>();
            if open.is_yielded() || calls.is_empty() {
                return Err(wit::BindingError::Unsupported);
            }
            let mut pending = Vec::with_capacity(calls.len());
            for call in calls {
                let operation = journal
                    .state()
                    .external_operations()
                    .iter()
                    .find(|operation| !operation.is_closed() && operation.registration().call == call)
                    .ok_or(wit::BindingError::Unsupported)?;
                if !matches!(
                    operation.dispatch_state(),
                    DispatchState::Accepted(_) | DispatchState::Completed
                ) {
                    return Err(wit::BindingError::Unsupported);
                }
                pending.push(wit::RetainedOperation {
                    producer_id: operation.producer().as_str().to_owned(),
                    operation_id: operation.registration().id.as_str().to_owned(),
                    call_id: call.id.as_str().to_owned(),
                    request_digest: operation.registration().request_digest.to_string(),
                });
            }
            journal
                .append_merging_inputs(JournalEvent::TurnYielded)
                .await
                .map_err(|_| wit::BindingError::Unsupported)?;
            // The settlement decides the claim itself. `unavailable` would promise that nothing was yielded.
            admitted.allowed()?;
            admitted
                .grant
                .store
                .settle(&admitted.grant.claim, Settlement::Cutoff)
                .await
                .map_err(|_| wit::BindingError::Unsupported)?;
            Ok(wit::RetainedWork {
                session_id: admitted.grant.session.as_str().to_owned(),
                journal_id: admitted.grant.journal.as_str().to_owned(),
                pending,
            })
        }
    }
}
