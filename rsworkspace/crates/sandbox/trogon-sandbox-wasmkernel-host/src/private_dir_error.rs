use std::io;
use std::path::PathBuf;

/// A folder that may not hold compiled code or saved states.
#[derive(Debug, thiserror::Error)]
pub(crate) enum PrivateDirError {
    #[error("{path}: {source}", path = .path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("{}: not a folder, or a symbolic link to one", .0.display())]
    NotADirectory(PathBuf),
    #[error("{}: must belong to this account and be writable by no other", .0.display())]
    Shared(PathBuf),
    #[error("{}: another host uses it", .0.display())]
    InUse(PathBuf),
}
