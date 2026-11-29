//! Explicit native journal capability for durable SDK intake.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use trogonai_harness_host::journal::JournalId;
use trogonai_harness_host::{CancelToken, PrivateStore};
use trogonai_harness_host_native::durable_journal::DurableJournalStore;
use trogonai_harness_sdk::{Error, JournalCapability, QueueError, SessionId};

pub use trogonai_harness_host_native::durable_journal::DurableJournalLimits as JournalLimits;

/// Descriptor for one explicitly selected native journal root.
pub struct LocalJournal {
    root: PathBuf,
    limits: JournalLimits,
}

impl LocalJournal {
    /// Validates configuration without opening or creating native storage.
    pub fn new(root: impl AsRef<Path>, limits: JournalLimits) -> Result<Self, Error> {
        if !root.as_ref().is_absolute() {
            return Err(Error::InvalidInput("journal root must be absolute"));
        }
        Ok(Self {
            root: root.as_ref().to_path_buf(),
            limits,
        })
    }

    /// Opens existing private storage for this exact session, without a claim.
    pub async fn for_session(&self, id: &SessionId) -> Result<JournalCapability, Error> {
        let directory = trogonai_harness_host_native::private_state::open_private_dir(&self.root)
            .map_err(|_| QueueError::Unavailable)?;
        let stat = directory.stat().await.map_err(|_| QueueError::Unavailable)?;
        if !stat.is_private_dir() || stat.owner.is_none() {
            return Err(QueueError::Unavailable.into());
        }
        let store = DurableJournalStore::new(
            PrivateStore::new(directory),
            Arc::new(trogonai_harness_host_native::SystemClock::new()),
            Arc::new(trogonai_harness_host_native::BlockingTimer),
            CancelToken::new(),
            self.limits,
        )
        .map_err(|_| QueueError::Unavailable)?;
        let journal = JournalId::new(id.as_str()).map_err(|_| QueueError::BindingMismatch)?;
        Ok(JournalCapability::admitted(id.clone(), journal, Arc::new(store)))
    }
}
