use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum WatcherError {
    #[error("invalid watcher id")]
    Id,
    #[error("invalid watcher delivery target")]
    Target,
    #[error("watcher id already exists")]
    Exists,
    #[error("watcher id does not exist")]
    Missing,
}
