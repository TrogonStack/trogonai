use std::io;

use trogon_sandbox_contract::Digest;

/// The saved state cannot be restored.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SavedStateError {
    #[error("the saved state: {0}")]
    Io(#[from] io::Error),
    #[error("the saved state has the digest {got}, not {expected}")]
    Digest { got: Digest, expected: Digest },
    #[error("the saved state has {saved} bytes of memory, not {expected}")]
    Memory { saved: u64, expected: u64 },
    #[error("the saved state: {0}")]
    Unreadable(String),
}
