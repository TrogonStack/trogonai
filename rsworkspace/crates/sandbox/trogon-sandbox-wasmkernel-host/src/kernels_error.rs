use std::io;
use std::path::PathBuf;

use trogon_sandbox_contract::Digest;
use wasmkernel_sandbox::Error;

/// The kernel folder is not the one the operator pinned.
#[derive(Debug, thiserror::Error)]
pub(crate) enum KernelsError {
    #[error("{path}: {source}", path = .path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("SHA256SUMS has the digest {got}, not {expected}")]
    Digest { got: Digest, expected: Digest },
    #[error("SHA256SUMS does not list {0}")]
    NotListed(&'static str),
    #[error(transparent)]
    Set(Box<Error>),
}

impl<E: Into<Error>> From<E> for KernelsError {
    fn from(e: E) -> Self {
        Self::Set(Box::new(e.into()))
    }
}
