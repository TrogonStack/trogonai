//! What runs beside a session's usage ledger: the worker settling generations
//! the gateway has not priced yet, and the sinks its facts and checkpoints go
//! out through.

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

use trogonai_harness_host::{CancelToken, Timer, Tracer, trace_log};
use trogonai_harness_types::Credential;

use crate::generation::provider::GenerationUsageProvider;
use crate::session::checkpoint::CheckpointWriter;
use crate::session::ledger::LedgerAccess;
use crate::session::publication::{ProfilePublisher, Publisher};
use crate::session::reconciliation::{
    MAX_ATTEMPTS, Reconciler, ReconciliationOrder, ReconciliationSupervisor, WorkerState,
};

/// A ledger shared between the session that owns it and the worker settling it.
pub type SharedLedger = Rc<dyn LedgerAccess>;

mod constants;
use constants::TRACE_SCOPE;

/// A worker settling pending generations, and the flag that stops it.
struct ReconciliationWorker {
    future: Pin<Box<dyn Future<Output = ()>>>,
    cancel: CancelToken,
}

/// What a reconciliation worker asks the gateway through, and what it waits
/// with between rounds.
#[derive(Clone)]
pub struct ReconciliationSurroundings {
    /// Where a generation's price is looked up.
    pub provider: Arc<dyn GenerationUsageProvider>,
    /// What a retry's wait is spent on.
    pub timer: Arc<dyn Timer>,
}

/// The reconciliation worker and publication sinks of one session.
#[derive(Default)]
pub struct SessionUsageWorkers {
    supervisor: Rc<RefCell<ReconciliationSupervisor>>,
    worker: RefCell<Option<ReconciliationWorker>>,
    waker: RefCell<Option<Waker>>,
    publication_sink: RefCell<Option<Rc<dyn ProfilePublisher>>>,
    checkpoint_sink: RefCell<Option<Rc<dyn CheckpointWriter>>>,
}

impl SessionUsageWorkers {
    /// A session with nothing settling and nowhere to publish.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a worker is settling generations right now.
    #[must_use]
    pub fn is_reconciling(&self) -> bool {
        self.worker.borrow().is_some()
    }

    /// `startReconciliation`: settles what `runtime`'s ledger is waiting on
    /// with `credential`, unless a worker already is or the credential is one
    /// the session refuses.
    pub fn start_reconciliation(
        &self,
        runtime: SharedLedger,
        credential: &Credential,
        surroundings: ReconciliationSurroundings,
    ) {
        let order = self.supervisor.borrow_mut().offer(credential, self.worker_state());
        match order {
            ReconciliationOrder::Refused | ReconciliationOrder::Unchanged => return,
            ReconciliationOrder::Stop => {
                self.worker.borrow_mut().take();
                return;
            }
            ReconciliationOrder::Restart => {
                self.worker.borrow_mut().take();
            }
        }
        if runtime.ledger().pending().is_empty() {
            return;
        }
        let cancel = CancelToken::new();
        let future = Self::worker_main(
            runtime,
            credential.clone(),
            surroundings,
            Rc::clone(&self.supervisor),
            cancel.clone(),
        );
        *self.worker.borrow_mut() = Some(ReconciliationWorker {
            future: Box::pin(future),
            cancel,
        });
        if let Some(waker) = self.waker.borrow_mut().take() {
            waker.wake();
        }
    }

    /// `reconciliationThreadMain`: settles until nothing is pending, going
    /// round again when work arrived while it was settling.
    async fn worker_main(
        runtime: SharedLedger,
        credential: Credential,
        surroundings: ReconciliationSurroundings,
        supervisor: Rc<RefCell<ReconciliationSupervisor>>,
        cancel: CancelToken,
    ) {
        let mut observed = supervisor.borrow().epoch();
        while !cancel.is_cancelled() {
            Reconciler::new(
                runtime.as_ref(),
                surroundings.provider.as_ref(),
                surroundings.timer.as_ref(),
            )
            .run(&credential, &cancel, MAX_ATTEMPTS)
            .await;
            if cancel.is_cancelled() {
                return;
            }
            let arrived = supervisor.borrow().work_arrived_since(observed);
            if !arrived {
                return;
            }
            observed = supervisor.borrow().epoch();
        }
    }

    /// `cancelReconciliation`: stops the worker, keeping the credential it
    /// was settling with as the one in use.
    pub fn cancel_reconciliation(&self) {
        self.supervisor.borrow_mut().cancel();
        if let Some(worker) = self.worker.borrow_mut().take() {
            worker.cancel.cancel();
        }
    }

    /// Drives the worker one step: `Ready` when the worker it was driving has
    /// finished, `Pending` while it settles or while there is none to drive.
    pub fn poll_worker(&self, cx: &mut Context<'_>) -> Poll<()> {
        let mut slot = self.worker.borrow_mut();
        let Some(worker) = slot.as_mut() else {
            *self.waker.borrow_mut() = Some(cx.waker().clone());
            return Poll::Pending;
        };
        match worker.future.as_mut().poll(cx) {
            Poll::Ready(()) => {
                slot.take();
                Poll::Ready(())
            }
            Poll::Pending => Poll::Pending,
        }
    }

    /// `finishProfilePublicationsBeforeShutdown`: hands the profile what it
    /// still owes it, and says so when something is left behind.
    pub async fn finish_profile_publications_before_shutdown(&self, runtime: &dyn LedgerAccess, tracer: &Tracer) {
        self.flush_profile_publications(runtime).await;
        let left_behind = runtime.ledger().publication_backlog().len();
        if left_behind > 0 {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "usage profile publication incomplete facts={left_behind}"
            );
        }
    }

    /// `configurePublicationSink`: where profile facts go from now on, flushed
    /// to right away when there is somewhere.
    pub async fn configure_publication_sink(&self, sink: Option<Rc<dyn ProfilePublisher>>, runtime: &dyn LedgerAccess) {
        let flush = sink.is_some();
        *self.publication_sink.borrow_mut() = sink;
        if flush {
            self.flush_profile_publications(runtime).await;
        }
    }

    /// `configureCheckpointSink`: where the ledger's checkpoints go from now on.
    pub fn configure_checkpoint_sink(&self, sink: Option<Rc<dyn CheckpointWriter>>) {
        *self.checkpoint_sink.borrow_mut() = sink;
    }

    /// Where the ledger's checkpoints go, while somewhere is configured.
    #[must_use]
    pub fn checkpoint_sink(&self) -> Option<Rc<dyn CheckpointWriter>> {
        self.checkpoint_sink.borrow().clone()
    }

    /// Whether profile facts have somewhere to go.
    #[must_use]
    pub fn has_publication_sink(&self) -> bool {
        self.publication_sink.borrow().is_some()
    }

    /// `flushProfilePublications`: a no-op without a sink.
    async fn flush_profile_publications(&self, runtime: &dyn LedgerAccess) {
        let sink = self.publication_sink.borrow().clone();
        if let Some(sink) = sink {
            Publisher::new(runtime, sink.as_ref()).flush().await;
        }
    }

    fn worker_state(&self) -> WorkerState {
        if self.is_reconciling() {
            WorkerState::Running
        } else {
            WorkerState::Idle
        }
    }
}

impl std::fmt::Debug for SessionUsageWorkers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionUsageWorkers")
            .field("reconciling", &self.is_reconciling())
            .field("publication_sink", &self.has_publication_sink())
            .field("checkpoint_sink", &self.checkpoint_sink.borrow().is_some())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
