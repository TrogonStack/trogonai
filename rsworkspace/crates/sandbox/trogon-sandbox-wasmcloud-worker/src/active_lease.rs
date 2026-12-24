use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_protocol::{AuthorityResourceId, AuthorityTaskCompletion};

/// A lease attempt the worker is running.
pub(crate) struct ActiveLease {
    pub(crate) resource: AuthorityResourceId,
    pub(crate) completion: AuthorityTaskCompletion,
    pub(crate) cancel: CancellationToken,
    pub(crate) finished: watch::Receiver<bool>,
}
