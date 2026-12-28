use std::io;

/// The folder of a lease cannot be made or removed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LeaseDirsError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("the folder of the leases must be a folder only this account can use")]
    NotPrivate,
    #[error("the host of the lease still runs")]
    HostRuns,
    #[error(transparent)]
    Task(#[from] tokio::task::JoinError),
}
