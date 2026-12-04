use std::num::NonZeroU64;
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_host::journal::{
    JournalCursor, JournalEpoch, JournalId, JournalLoad, JournalSequence, JournalStore, JournalStoreError, LoadBounds,
};
use trogonai_harness_types::{ContentHash, SessionId};

use crate::bindings::trogonstack::trogonai::guest_journal as wit;

pub(super) struct WasmJournalStore(wit::HostJournal);

impl WasmJournalStore {
    pub(super) async fn open(id: &SessionId) -> Result<Arc<Self>, JournalStoreError> {
        wit::open(id.as_str().to_owned())
            .await
            .map(|resource| Arc::new(Self(resource)))
            .map_err(error)
    }

    pub(super) fn id() -> JournalId {
        JournalId::new("host-bound-session-journal").expect("fixed journal adapter identity")
    }

    fn check(id: &JournalId) -> Result<(), JournalStoreError> {
        if *id == Self::id() {
            Ok(())
        } else {
            Err(JournalStoreError::Invalid)
        }
    }
}

#[async_trait]
impl JournalStore for WasmJournalStore {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        Self::check(id)?;
        let loaded = self
            .0
            .load(bounds.bytes() as u32, bounds.events() as u32)
            .await
            .map_err(error)?;
        let bytes = loaded
            .events
            .iter()
            .try_fold(loaded.snapshot.as_ref().map_or(0, Vec::len), |sum, bytes| {
                sum.checked_add(bytes.len())
            })
            .ok_or(JournalStoreError::TooLarge)?;
        if bytes > bounds.bytes() || loaded.events.len() > bounds.events() {
            return Err(JournalStoreError::TooLarge);
        }
        Ok(JournalLoad {
            cursor: from_wit(loaded.position)?,
            snapshot: loaded.snapshot,
            events: loaded.events,
        })
    }
    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        Self::check(id)?;
        from_wit(self.0.append(to_wit(expected), event.to_vec()).await.map_err(error)?)
    }
    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        Self::check(id)?;
        self.0
            .checkpoint(to_wit(expected), snapshot.to_vec())
            .await
            .map_err(error)
    }
    async fn put_blob(&self, id: &JournalId, digest: &ContentHash, bytes: &[u8]) -> Result<(), JournalStoreError> {
        Self::check(id)?;
        self.0
            .put_blob(digest.as_bytes().to_vec(), bytes.to_vec())
            .await
            .map_err(error)
    }
    async fn get_blob(&self, id: &JournalId, digest: &ContentHash) -> Result<Option<Vec<u8>>, JournalStoreError> {
        Self::check(id)?;
        self.0.get_blob(digest.as_bytes().to_vec()).await.map_err(error)
    }
}

fn to_wit(cursor: JournalCursor) -> wit::Cursor {
    wit::Cursor {
        epoch: cursor.epoch.get(),
        sequence: cursor.sequence.get(),
    }
}
fn from_wit(cursor: wit::Cursor) -> Result<JournalCursor, JournalStoreError> {
    Ok(JournalCursor {
        epoch: JournalEpoch::new(NonZeroU64::new(cursor.epoch).ok_or(JournalStoreError::Invalid)?),
        sequence: JournalSequence::new(cursor.sequence),
    })
}
fn error(error: wit::JournalError) -> JournalStoreError {
    match error {
        wit::JournalError::Unauthorized | wit::JournalError::Invalid => JournalStoreError::Invalid,
        wit::JournalError::Fenced => JournalStoreError::Fenced,
        wit::JournalError::ConflictingAppend => JournalStoreError::ConflictingAppend,
        wit::JournalError::Unavailable => JournalStoreError::Unavailable,
        wit::JournalError::TooLarge => JournalStoreError::TooLarge,
        wit::JournalError::BlobsUnsupported => JournalStoreError::BlobsUnsupported,
    }
}
