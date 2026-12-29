use std::rc::Rc;
use std::sync::Arc;

use futures_util::lock::Mutex;
use trogonai_harness_acp::embedding::{Disposition, SessionRuntime};
use trogonai_harness_agent::portable_journal::JournalError;
use trogonai_harness_host::journal::JournalStoreError;
use trogonai_harness_session::{RecoveryCheckpointDisposition, RecoveryToolState};
use trogonai_harness_types::OperationId;

use super::bindings::exports::trogonstack::trogonai::durable_worker_v1 as wit;
use super::bindings::trogonstack::trogonai::durable_journal_v1 as journal;
use super::durable_store::BoundStore;
use super::embedding::{Journal, Session};

pub(super) enum Ownership {
    Unbound,
    Attaching,
    Attached(Arc<BoundStore>),
    Activated(Arc<BoundStore>, OperationId),
    Restored(Arc<BoundStore>),
    Suspended,
}

/// A current host-bound lifecycle handle, with no retained authority after suspension.
pub struct Worker {
    runtime: Rc<SessionRuntime<super::WasiHttpTransport>>,
    journal: Rc<Journal>,
    store: Arc<BoundStore>,
    ownership: Rc<Mutex<Ownership>>,
}

impl Worker {
    fn new(session: &Session, store: Arc<BoundStore>) -> Self {
        Self {
            runtime: session.runtime.clone(),
            journal: session.journal.clone(),
            store,
            ownership: session.ownership.clone(),
        }
    }

    async fn check_session(&self) -> Result<(), wit::LifecycleError> {
        if self.journal.is_closed() {
            return Err(wit::LifecycleError::Closed);
        }
        if self.runtime.is_cancelled() {
            return Err(wit::LifecycleError::Cancelled);
        }
        if self.runtime.has_pending_permission() {
            return Err(wit::LifecycleError::PendingApproval);
        }
        self.store
            .current(journal::ClaimAccess::Execution)
            .await
            .map_err(authority_error)
    }
}

impl wit::Guest for super::bindings::Component {
    type Worker = Worker;

    async fn reopen(
        session_id: String,
        configuration: Option<Vec<u8>>,
    ) -> Result<wit::Restoration, wit::LifecycleError> {
        let store = BoundStore::open_confirmed(&session_id).await.map_err(admission_error)?;
        let session = Session::open_bound(configuration, store.clone())
            .await
            .map_err(|_| wit::LifecycleError::Denied)?;
        let worker = Worker::new(&session, store);
        Ok(wit::Restoration {
            session: wit::Session::new(session),
            worker: wit::Worker::new(worker),
        })
    }

    async fn attach(session: wit::SessionBorrow<'_>) -> Result<wit::Worker, wit::LifecycleError> {
        let session = session.get::<Session>();
        let mut ownership = session.ownership.lock().await;
        let store = BoundStore::open_confirmed(session.canonical_id())
            .await
            .map_err(admission_error)?;
        if session.journal.is_closed() {
            return Err(wit::LifecycleError::Closed);
        }
        if session.runtime.is_cancelled() {
            return Err(wit::LifecycleError::Cancelled);
        }
        if session.runtime.has_pending_permission() {
            return Err(wit::LifecycleError::PendingApproval);
        }
        if !matches!(*ownership, Ownership::Unbound) || session.journal.is_active() {
            return Err(wit::LifecycleError::Denied);
        }
        // A cancelled attach may already have installed the runtime's authority.
        // Only a confirmed attachment can admit another command on this handle.
        *ownership = Ownership::Attaching;
        session
            .runtime
            .attach_confirmed_worker(store.clone(), store.claim.clone())
            .await
            .map_err(|error| match error {
                JournalError::Store(JournalStoreError::Unavailable) => wit::LifecycleError::Unavailable,
                JournalError::Store(JournalStoreError::Fenced) => wit::LifecycleError::Stale,
                _ => wit::LifecycleError::Denied,
            })?;
        *ownership = Ownership::Attached(store.clone());
        Ok(wit::Worker::new(Worker::new(session, store)))
    }
}

impl wit::GuestWorker for Worker {
    async fn activate(&self, request_id: String) -> wit::CommandResult {
        let rejected = |message: String| wit::CommandResult {
            request_id: request_id.clone(),
            disposition: super::bindings::exports::trogonstack::trogonai::agent::Disposition::Rejected,
            message: Some(message),
        };
        let Ok(operation) = OperationId::new(&request_id) else {
            return rejected("invalid activation request id".into());
        };
        let mut ownership = self.ownership.lock().await;
        if let Err(error) = self.check_session().await {
            return rejected(format!("durable activation refused: {error:?}"));
        }
        match &*ownership {
            Ownership::Activated(_, previous) if *previous == operation => {
                return super::embedding::command(self.runtime.result(&request_id));
            }
            Ownership::Restored(_) => {}
            _ => return rejected("worker has no activation for this request".into()),
        }
        if self.journal.is_active() || self.runtime.result(&request_id).disposition != Disposition::Unknown {
            return rejected("turn active or request id already in use".into());
        }
        let Some(state) = self.runtime.journal_state().await else {
            return rejected("durable journal unavailable".into());
        };
        let Some(open) = state.open_turn() else {
            return rejected("no interrupted turn".into());
        };
        let checkpoint = open.checkpoint();
        if checkpoint.disposition != RecoveryCheckpointDisposition::Continuable
            || checkpoint.authority.credential_identity.is_none()
            || checkpoint.authority.credential_source.is_none()
        {
            return rejected("turn has no resumable authority".into());
        }
        let yielded = open.is_yielded();
        if yielded {
            if open.ambiguous_calls().any(|call| {
                !state
                    .external_operations()
                    .iter()
                    .any(|operation| operation.registration().call == *call && operation.pending_result().is_some())
            }) {
                return rejected("external completion still pending".into());
            }
        } else if open.ambiguous_calls().next().is_some()
            || state
                .external_operations()
                .iter()
                .any(|operation| !operation.is_closed())
            || checkpoint.tool_state == RecoveryToolState::Uncertain
            || checkpoint.attempts.outstanding_reservation()
        {
            return rejected("interrupted turn requires reconciliation".into());
        }
        drop(state);
        if let Err(error) = self.store.begin().await {
            return rejected(format!("durable owner start refused: {error:?}"));
        }
        let (receipt, task) = if yielded {
            match self.runtime.activate_yielded(&request_id).await {
                Ok(value) => value,
                Err(error) => {
                    return rejected(format!("durable completion application refused: {error}"));
                }
            }
        } else {
            self.runtime.resume_in_fresh_host(&request_id).await
        };
        if let Some(task) = task {
            *ownership = Ownership::Activated(self.store.clone(), operation);
            self.journal.spawn(task);
        }
        super::embedding::command(receipt)
    }

    async fn suspend(&self) -> Result<wit::Suspension, wit::LifecycleError> {
        let mut ownership = self.ownership.lock().await;
        self.check_session().await?;
        if !matches!(*ownership, Ownership::Attached(_) | Ownership::Activated(_, _)) || !self.journal.is_active() {
            return Err(wit::LifecycleError::Closed);
        }
        let retained = self.store.suspend().await.map_err(binding_error)?;
        *ownership = Ownership::Suspended;
        self.journal.close();
        if retained.session_id != self.store.session.as_str()
            || retained.journal_id != self.store.claim.journal_id().as_str()
            || retained.pending.is_empty()
        {
            return Err(wit::LifecycleError::Denied);
        }
        Ok(wit::Suspension {
            session_id: retained.session_id,
            journal_id: retained.journal_id,
            pending: retained
                .pending
                .into_iter()
                .map(|pending| wit::PendingOperation {
                    producer_id: pending.producer_id,
                    operation_id: pending.operation_id,
                    call_id: pending.call_id,
                    request_digest: pending.request_digest,
                })
                .collect(),
        })
    }
}

fn admission_error(error: journal::AdmissionError) -> wit::LifecycleError {
    match error {
        journal::AdmissionError::Denied => wit::LifecycleError::Denied,
        journal::AdmissionError::Stale => wit::LifecycleError::Stale,
        journal::AdmissionError::Unsupported => wit::LifecycleError::Unsupported,
        journal::AdmissionError::Unavailable => wit::LifecycleError::Unavailable,
    }
}

fn binding_error(error: journal::BindingError) -> wit::LifecycleError {
    match error {
        journal::BindingError::Denied => wit::LifecycleError::Denied,
        journal::BindingError::Stale => wit::LifecycleError::Stale,
        journal::BindingError::Unsupported => wit::LifecycleError::Unsupported,
        journal::BindingError::Unavailable => wit::LifecycleError::Unavailable,
    }
}

fn authority_error(error: journal::AuthorityError) -> wit::LifecycleError {
    match error {
        journal::AuthorityError::Denied => wit::LifecycleError::Denied,
        journal::AuthorityError::Unavailable => wit::LifecycleError::Unavailable,
        journal::AuthorityError::Unsupported => wit::LifecycleError::Unsupported,
        _ => wit::LifecycleError::Stale,
    }
}
