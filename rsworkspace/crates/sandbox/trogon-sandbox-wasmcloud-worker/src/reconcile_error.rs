use trogon_sandbox_protocol::AttemptLedgerError;

use crate::HostControlError;

/// Why startup reconciliation could not run.
#[derive(Debug, thiserror::Error)]
pub enum ReconcileError {
    #[error("could not list the workloads of the namespace: {0}")]
    Host(#[from] HostControlError),
    #[error("could not read the attempts from the ledger: {0}")]
    Ledger(#[from] AttemptLedgerError),
    #[error("could not mark reclaimed workload {name} cleaned: {message}")]
    MarkCleaned { name: String, message: String },
    #[error("could not access the image retirement journal: {0}")]
    ImageJournal(#[source] std::io::Error),
}
