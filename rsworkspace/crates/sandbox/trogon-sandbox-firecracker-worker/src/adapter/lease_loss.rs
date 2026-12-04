use std::fmt;
use std::sync::Arc;

use tracing::warn;
use trogon_sandbox_contract::LeaseId;
use trogon_sandbox_protocol::{AttemptLedger, LostBackend};

use super::{FirecrackerProvider, LeaseAccess, LeaseLossSink};

/// Why a lease this worker granted can no longer be served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseLoss {
    /// The VMM exited while the lease was still held.
    VmExited { status: String },
    /// A previous run of this worker started the VM, and VMs are not handed over.
    WorkerRestarted,
    /// The worker shut down, taking its VMs with it.
    WorkerStopped,
}

impl fmt::Display for LeaseLoss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::VmExited { status } => write!(f, "the microVM stopped unexpectedly ({status})"),
            Self::WorkerRestarted => write!(f, "the worker restarted and reclaimed the microVM"),
            Self::WorkerStopped => write!(f, "the worker shut down and stopped the microVM"),
        }
    }
}

/// Where a lost lease is reported: the loss sink, and the dispatch ledger the authority guard reports it to the
/// broker from.
#[derive(Clone)]
pub(super) struct LossReport {
    sink: Option<Arc<dyn LeaseLossSink>>,
    ledger: Option<Arc<AttemptLedger>>,
}

impl LossReport {
    /// Reports the loss and waits until the ledger records it. Must not run while the lease's ledger gate is held.
    pub(super) async fn lost(&self, lease: &LeaseId, loss: &LeaseLoss, backend: LostBackend) {
        self.tell_sink(lease, loss).await;
        if let Some(ledger) = self.ledger.clone() {
            record(ledger, lease.clone(), backend).await;
        }
    }

    /// Reports the loss and records it in the ledger on its own task, which waits for the lease's ledger gate.
    pub(super) async fn lost_in_background(&self, lease: &LeaseId, loss: &LeaseLoss, backend: LostBackend) {
        self.tell_sink(lease, loss).await;
        if let Some(ledger) = self.ledger.clone() {
            tokio::spawn(record(ledger, lease.clone(), backend));
        }
    }

    async fn tell_sink(&self, lease: &LeaseId, loss: &LeaseLoss) {
        if let Some(sink) = &self.sink {
            sink.lost(lease, loss).await;
        }
    }
}

async fn record(ledger: Arc<AttemptLedger>, lease: LeaseId, backend: LostBackend) {
    if let Err(error) = ledger.record_lease_lost(&lease, backend).await {
        warn!(lease_id = %lease, %error, "recording a lost lease in the dispatch ledger failed");
    }
}

impl FirecrackerProvider {
    pub async fn answers_for(&self, lease: &LeaseId) -> bool {
        self.active.lock().await.contains_key(lease.as_str()) || self.losses.lock().await.contains_key(lease.as_str())
    }

    pub async fn access(&self, lease: &LeaseId) -> LeaseAccess {
        if let Some(loss) = self.losses.lock().await.get(lease.as_str()).cloned() {
            return LeaseAccess::Lost(loss);
        }
        match self.active.lock().await.get(lease.as_str()) {
            Some(vm) => LeaseAccess::Live(vm.agent.clone()),
            None => LeaseAccess::NotHeld,
        }
    }

    /// Where this provider reports a lost lease. The ledger is the one open now, if any: a lease dispatched through
    /// it opened it first.
    pub(super) fn loss_report(&self) -> LossReport {
        LossReport {
            sink: self.loss_sink.clone(),
            ledger: self.dispatch_ledger.get().cloned(),
        }
    }

    /// Records the loss and waits until the ledger has it. Must not run while the lease's ledger gate is held.
    pub(super) async fn record_loss(&self, lease: &LeaseId, loss: LeaseLoss, backend: LostBackend) {
        self.losses.lock().await.insert(lease.as_str().to_owned(), loss.clone());
        self.loss_report().lost(lease, &loss, backend).await;
    }
}
