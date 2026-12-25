use crate::guest_unsupported_error::GuestUnsupportedError;
use crate::native_options_error::NativeOptionsError;
use crate::privileged_unsupported_error::PrivilegedUnsupportedError;
use crate::resource_unsupported_error::ResourceUnsupportedError;
use crate::snapshot_error::SnapshotError;
use crate::vault_binding_unsupported_error::VaultBindingUnsupportedError;

/// Why a [`Provider`](crate::Provider) operation failed.
#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    /// The lease's vendor-specific options were refused.
    #[error(transparent)]
    NativeOptions(#[from] NativeOptionsError),
    /// The lease asked for elevated capabilities the provider cannot grant.
    #[error(transparent)]
    PrivilegedUnsupported(#[from] PrivilegedUnsupportedError),
    /// The lease named a guest platform the worker does not run.
    #[error(transparent)]
    GuestUnsupported(#[from] GuestUnsupportedError),
    /// The lease asked for a machine size outside what the provider advertises.
    #[error(transparent)]
    ResourceUnsupported(#[from] ResourceUnsupportedError),
    /// The lease asked for an Agent Vault runtime binding on a path no egress proxy can serve.
    #[error(transparent)]
    VaultBindingUnsupported(#[from] VaultBindingUnsupportedError),
    /// A snapshot could not be taken.
    #[error(transparent)]
    Snapshot(#[from] SnapshotError),
    /// The backing platform failed.
    #[error(transparent)]
    Backend(Box<dyn std::error::Error + Send + Sync>),
}

impl ProviderError {
    /// A failure of the backing platform, carrying its own error.
    pub fn backend(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self::Backend(error.into())
    }
}

/// A ledger failure is a failure of the backing platform, still readable as one through
/// [`LedgerFailure`](crate::LedgerFailure).
impl From<crate::AttemptLedgerError> for ProviderError {
    fn from(error: crate::AttemptLedgerError) -> Self {
        Self::backend(error)
    }
}
