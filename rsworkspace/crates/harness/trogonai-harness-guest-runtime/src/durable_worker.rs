use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use trogonai_harness_acp::embedding::SessionRuntime;
use trogonai_harness_agent::portable_journal::JournalError;
use trogonai_harness_host::journal::JournalStoreError;

use super::bindings::exports::trogonstack::trogonai::durable_worker_v1 as wit;
use super::bindings::trogonstack::trogonai::durable_journal_v1 as journal;
use super::durable_store::BoundStore;
use super::embedding::{Journal, Session};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ownership {
    Attached,
    Restored,
    Suspended,
}

/// A current host-bound lifecycle handle, with no retained authority after suspension.
pub struct Worker {
    runtime: Rc<SessionRuntime<super::WasiHttpTransport>>,
    journal: Rc<Journal>,
    store: Arc<BoundStore>,
    ownership: Cell<Ownership>,
}

impl Worker {
    fn new(session: &Session, store: Arc<BoundStore>, ownership: Ownership) -> Self {
        Self {
            runtime: session.runtime.clone(),
            journal: session.journal.clone(),
            store,
            ownership: Cell::new(ownership),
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
        let session = Session::open_bound(configuration, Some(store.clone()))
            .await
            .map_err(|_| wit::LifecycleError::Denied)?;
        let worker = Worker::new(&session, store, Ownership::Restored);
        Ok(wit::Restoration {
            session: wit::Session::new(session),
            worker: wit::Worker::new(worker),
        })
    }

    async fn attach(session: wit::SessionBorrow<'_>) -> Result<wit::Worker, wit::LifecycleError> {
        let session = session.get::<Session>();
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
        if session.bound.borrow().is_some() || session.journal.is_active() {
            return Err(wit::LifecycleError::Denied);
        }
        session
            .runtime
            .attach_confirmed_worker(store.clone(), store.claim.clone())
            .await
            .map_err(|error| match error {
                JournalError::Store(JournalStoreError::Unavailable) => wit::LifecycleError::Unavailable,
                _ => wit::LifecycleError::Denied,
            })?;
        *session.bound.borrow_mut() = Some(store.clone());
        Ok(wit::Worker::new(Worker::new(session, store, Ownership::Attached)))
    }
}

impl wit::GuestWorker for Worker {
    async fn activate(&self, request_id: String) -> wit::CommandResult {
        let rejected = |message: String| wit::CommandResult {
            request_id: request_id.clone(),
            disposition: super::bindings::exports::trogonstack::trogonai::agent::Disposition::Rejected,
            message: Some(message),
        };
        if let Err(error) = self.check_session().await {
            return rejected(format!("durable activation refused: {error:?}"));
        }
        if self.ownership.get() != Ownership::Restored {
            return super::embedding::command(self.runtime.result(&request_id));
        }
        if let Err(error) = self.store.begin().await {
            return rejected(format!("durable owner start refused: {error:?}"));
        }
        let (receipt, task) = match self.runtime.activate_yielded(&request_id).await {
            Ok(value) => value,
            Err(error) => {
                return rejected(format!("durable completion application refused: {error}"));
            }
        };
        if let Some(task) = task {
            self.ownership.set(Ownership::Attached);
            self.journal.spawn(task);
        }
        super::embedding::command(receipt)
    }

    async fn suspend(&self) -> Result<wit::Suspension, wit::LifecycleError> {
        self.check_session().await?;
        if self.ownership.get() != Ownership::Attached || !self.journal.is_active() {
            return Err(wit::LifecycleError::Closed);
        }
        let retained = self.store.suspend().await.map_err(binding_error)?;
        self.ownership.set(Ownership::Suspended);
        self.journal.close();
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
