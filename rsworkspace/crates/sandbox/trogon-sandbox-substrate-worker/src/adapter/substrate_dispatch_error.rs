use trogon_sandbox_protocol::AttemptLedgerError;

use super::SubstrateError;

/// Why a targeted dispatch or cleanup could not be served.
#[derive(Debug, thiserror::Error)]
pub enum SubstrateDispatchError {
    #[error("this worker keeps no dispatch ledger, so it takes no targeted dispatch")]
    NotConfigured,
    #[error("the worker already keeps a dispatch ledger")]
    AlreadyConfigured,
    #[error("a targeted dispatch must name its attempt")]
    Untargeted,
    #[error("the dispatch is addressed to another worker or provider")]
    TargetMismatch,
    #[error("the attempt's actor is not held by this worker")]
    NotHeld,
    #[error("the attempt's receipt does not name an actor address")]
    UnreadableReceipt,
    #[error("the attempt's actor claim has no confirmed resource UID; reconcile it before cleaning up")]
    UnconfirmedClaim,
    #[error(transparent)]
    Ledger(#[from] AttemptLedgerError),
    #[error(transparent)]
    Provider(#[from] SubstrateError),
}
