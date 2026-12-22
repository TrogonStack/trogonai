use trogon_sandbox_contract::SandboxIdError;
use trogon_sandbox_protocol::{
    AttemptLedgerError, DeviceUnsupportedError, LedgerFailure, NativeOptionsError, PrivilegedUnsupportedError,
    ResourceUnsupportedError,
};

use crate::WasmcloudLeaseError;

/// Why a targeted dispatch or cleanup could not be served.
#[derive(Debug, thiserror::Error)]
pub enum WasmcloudDispatchError {
    #[error("a targeted dispatch must name its attempt")]
    Untargeted,
    #[error("the dispatch is addressed to another worker or provider")]
    TargetMismatch,
    #[error(transparent)]
    Ledger(#[from] AttemptLedgerError),
    #[error(transparent)]
    Refused(#[from] PrivilegedUnsupportedError),
    #[error(transparent)]
    DeviceUnsupported(#[from] DeviceUnsupportedError),
    #[error(transparent)]
    ResourceUnsupported(#[from] ResourceUnsupportedError),
    #[error(transparent)]
    NativeOptions(#[from] NativeOptionsError),
    #[error(transparent)]
    SandboxId(#[from] SandboxIdError),
    #[error(transparent)]
    Lease(#[from] WasmcloudLeaseError),
}

impl LedgerFailure for WasmcloudDispatchError {
    fn ledger_failure(&self) -> Option<&AttemptLedgerError> {
        match self {
            Self::Ledger(error) | Self::Lease(WasmcloudLeaseError::Ledger(error)) => Some(error),
            _ => None,
        }
    }
}
