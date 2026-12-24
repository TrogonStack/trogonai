//! Private, locked, acknowledged storage for portable component journals.

use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_host::journal::{
    JournalCursor, JournalEpoch, JournalId, JournalLoad, JournalSequence, JournalStore, JournalStoreError, LoadBounds,
    MAX_LOAD_BYTES, MAX_LOAD_EVENTS,
};
use trogonai_harness_host::private_state::{HostFailureError, LeafName, PrivateFileLock, PrivateStore};
use trogonai_harness_host::{CancelToken, Clock, Timer};
use trogonai_harness_types::ContentHash;

mod constants;
use constants::{HEADER, MAX_BLOB_FILES, MAX_RECORD};

/// A journal directory selected and opened by the native application.
/// Names supplied by a component never select this directory.
pub struct NativeJournalStore {
    directory: PrivateStore,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    cancel: CancelToken,
}

impl NativeJournalStore {
    /// Uses an already-open private directory and the host's lock clock.
    #[must_use]
    pub fn new(directory: PrivateStore, clock: Arc<dyn Clock>, timer: Arc<dyn Timer>, cancel: CancelToken) -> Self {
        Self {
            directory,
            clock,
            timer,
            cancel,
        }
    }

    /// Fences every prior writer before an application authorizes recovery.
    pub async fn takeover(&self, id: &JournalId) -> Result<JournalCursor, JournalStoreError> {
        let _lock = self.lock(id).await?;
        let mut stored = self.read(id).await?;
        stored.cursor.epoch = stored.cursor.epoch.successor()?;
        stored.last_append = None;
        self.write(id, &stored).await?;
        Ok(stored.cursor)
    }

    async fn lock(&self, id: &JournalId) -> Result<PrivateFileLock, JournalStoreError> {
        self.directory
            .lock(
                &leaf(id, "lock"),
                Duration::from_secs(2),
                self.clock.as_ref(),
                self.timer.as_ref(),
                &self.cancel,
            )
            .await
            .map_err(|_| JournalStoreError::Unavailable)
    }

    async fn read(&self, id: &JournalId) -> Result<Stored, JournalStoreError> {
        let Some(bytes) = read_private(&self.directory, &leaf(id, "journal"), MAX_RECORD).await? else {
            return Ok(Stored::default());
        };
        Stored::decode(&bytes)
    }

    async fn admit_blob(&self, id: &JournalId, bytes: usize) -> Result<(), JournalStoreError> {
        let prefix = format!("{}.", ContentHash::of(id.as_str().as_bytes()));
        let temporary_prefix = format!(".{prefix}");
        let mut count = 0_usize;
        let mut used = 0_u64;
        for name in self
            .directory
            .handle()
            .children()
            .await
            .map_err(|_| JournalStoreError::Unavailable)?
        {
            let name_text = name.as_str();
            let is_blob = name_text.starts_with(&prefix) && name_text.ends_with(".blob");
            let is_temporary = name_text.starts_with(&temporary_prefix) && name_text.contains(".blob.tmp.");
            if !is_blob && !is_temporary {
                continue;
            }
            let stat = self
                .directory
                .handle()
                .stat_child(&name)
                .await
                .map_err(|_| JournalStoreError::Unavailable)?
                .ok_or(JournalStoreError::Unavailable)?;
            if !stat.is_private_file() {
                return Err(JournalStoreError::Invalid);
            }
            count = count.checked_add(1).ok_or(JournalStoreError::TooLarge)?;
            used = used.checked_add(stat.size).ok_or(JournalStoreError::TooLarge)?;
            if count >= MAX_BLOB_FILES
                || used
                    .checked_add(bytes as u64)
                    .is_none_or(|size| size > MAX_LOAD_BYTES as u64)
            {
                return Err(JournalStoreError::TooLarge);
            }
        }
        Ok(())
    }

    async fn put_blob_in_epoch(
        &self,
        id: &JournalId,
        epoch: Option<JournalEpoch>,
        digest: &ContentHash,
        bytes: &[u8],
    ) -> Result<(), JournalStoreError> {
        if bytes.len() > MAX_LOAD_BYTES {
            return Err(JournalStoreError::TooLarge);
        }
        if ContentHash::of(bytes) != *digest {
            return Err(JournalStoreError::Invalid);
        }
        let _lock = self.lock(id).await?;
        if let Some(epoch) = epoch
            && self.read(id).await?.cursor.epoch != epoch
        {
            return Err(JournalStoreError::Fenced);
        }
        let name = leaf(id, &format!("{digest}.blob"));
        if let Some(existing) = read_private(&self.directory, &name, MAX_LOAD_BYTES).await? {
            return if existing == bytes {
                self.directory
                    .sync()
                    .await
                    .map_err(|_| JournalStoreError::Unavailable)?;
                Ok(())
            } else {
                Err(JournalStoreError::Invalid)
            };
        }
        self.admit_blob(id, bytes.len()).await?;
        self.directory
            .replace(&name, bytes)
            .await
            .map_err(|_| JournalStoreError::Unavailable)
    }

    async fn get_blob_in_epoch(
        &self,
        id: &JournalId,
        epoch: Option<JournalEpoch>,
        digest: &ContentHash,
    ) -> Result<Option<Vec<u8>>, JournalStoreError> {
        let _lock = self.lock(id).await?;
        if let Some(epoch) = epoch
            && self.read(id).await?.cursor.epoch != epoch
        {
            return Err(JournalStoreError::Fenced);
        }
        let bytes = read_private(&self.directory, &leaf(id, &format!("{digest}.blob")), MAX_LOAD_BYTES).await?;
        if bytes.as_ref().is_some_and(|bytes| ContentHash::of(bytes) != *digest) {
            return Err(JournalStoreError::Invalid);
        }
        Ok(bytes)
    }

    async fn write(&self, id: &JournalId, stored: &Stored) -> Result<(), JournalStoreError> {
        let bytes = stored.encode()?;
        self.directory
            .replace(&leaf(id, "journal"), &bytes)
            .await
            .map_err(|_| JournalStoreError::Unavailable)
    }
}

#[expect(
    clippy::expect_used,
    reason = "a hex digest and a fixed suffix always name one directory entry"
)]
fn leaf(id: &JournalId, suffix: &str) -> LeafName {
    LeafName::new(format!("{}.{}", ContentHash::of(id.as_str().as_bytes()), suffix))
        .expect("hash and fixed suffix are a private leaf")
}

async fn read_private(
    directory: &PrivateStore,
    name: &LeafName,
    limit: usize,
) -> Result<Option<Vec<u8>>, JournalStoreError> {
    let file = match directory.handle().open_child_file(name).await {
        Ok(Some(file)) => file,
        Ok(None) | Err(HostFailureError::NotFound) => return Ok(None),
        Err(_) => return Err(JournalStoreError::Unavailable),
    };
    let stat = file.stat().await.map_err(|_| JournalStoreError::Unavailable)?;
    if !stat.is_private_file() {
        return Err(JournalStoreError::Invalid);
    }
    if stat.size > limit as u64 {
        return Err(JournalStoreError::TooLarge);
    }
    file.read_all(limit)
        .await
        .map(Some)
        .map_err(|_| JournalStoreError::Unavailable)
}

struct Stored {
    cursor: JournalCursor,
    snapshot_sequence: u64,
    snapshot: Option<Vec<u8>>,
    events: Vec<Vec<u8>>,
    last_append: Option<(u64, [u8; 32])>,
}

impl Default for Stored {
    fn default() -> Self {
        Self {
            cursor: JournalCursor {
                epoch: JournalEpoch::new(NonZeroU64::MIN),
                sequence: JournalSequence::default(),
            },
            snapshot_sequence: 0,
            snapshot: None,
            events: Vec::new(),
            last_append: None,
        }
    }
}

impl Stored {
    fn check_bounds(&self, bounds: LoadBounds) -> Result<(), JournalStoreError> {
        let bytes = self
            .events
            .iter()
            .try_fold(self.snapshot.as_ref().map_or(0, Vec::len), |sum, event| {
                sum.checked_add(event.len())
            })
            .ok_or(JournalStoreError::TooLarge)?;
        if bytes > bounds.bytes() || self.events.len() > bounds.events() {
            return Err(JournalStoreError::TooLarge);
        }
        Ok(())
    }

    fn encode(&self) -> Result<Vec<u8>, JournalStoreError> {
        self.check_bounds(LoadBounds::default())?;
        let mut bytes = HEADER.to_vec();
        for value in [
            self.cursor.epoch.get(),
            self.cursor.sequence.get(),
            self.snapshot_sequence,
            self.snapshot.as_ref().map_or(u64::MAX, |bytes| bytes.len() as u64),
            self.events.len() as u64,
            self.last_append.map_or(u64::MAX, |(seq, _)| seq),
        ] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.extend_from_slice(&self.last_append.map_or([0; 32], |(_, hash)| hash));
        if let Some(snapshot) = &self.snapshot {
            bytes.extend_from_slice(snapshot);
        }
        for event in &self.events {
            bytes.extend_from_slice(&(event.len() as u64).to_le_bytes());
            bytes.extend_from_slice(event);
        }
        Ok(bytes)
    }

    fn decode(bytes: &[u8]) -> Result<Self, JournalStoreError> {
        let mut bytes = bytes;
        if take(&mut bytes, HEADER.len())? != HEADER {
            return Err(JournalStoreError::Invalid);
        }
        let epoch = JournalEpoch::new(NonZeroU64::new(number(&mut bytes)?).ok_or(JournalStoreError::Invalid)?);
        let sequence = number(&mut bytes)?;
        let snapshot_sequence = number(&mut bytes)?;
        let snapshot_length = number(&mut bytes)?;
        let event_count = usize::try_from(number(&mut bytes)?).map_err(|_| JournalStoreError::TooLarge)?;
        let last_expected = number(&mut bytes)?;
        let hash: [u8; 32] = take(&mut bytes, 32)?
            .try_into()
            .map_err(|_| JournalStoreError::Invalid)?;
        if event_count > MAX_LOAD_EVENTS || snapshot_sequence.checked_add(event_count as u64) != Some(sequence) {
            return Err(JournalStoreError::Invalid);
        }
        let snapshot = if snapshot_length == u64::MAX {
            None
        } else {
            Some(
                take(
                    &mut bytes,
                    usize::try_from(snapshot_length).map_err(|_| JournalStoreError::TooLarge)?,
                )?
                .to_vec(),
            )
        };
        if snapshot.is_none() && snapshot_sequence != 0 {
            return Err(JournalStoreError::Invalid);
        }
        let mut events = Vec::with_capacity(event_count);
        for _ in 0..event_count {
            let length = usize::try_from(number(&mut bytes)?).map_err(|_| JournalStoreError::TooLarge)?;
            events.push(take(&mut bytes, length)?.to_vec());
        }
        if !bytes.is_empty() || (last_expected != u64::MAX && last_expected.checked_add(1) != Some(sequence)) {
            return Err(JournalStoreError::Invalid);
        }
        let stored = Self {
            cursor: JournalCursor {
                epoch,
                sequence: JournalSequence::new(sequence),
            },
            snapshot_sequence,
            snapshot,
            events,
            last_append: (last_expected != u64::MAX).then_some((last_expected, hash)),
        };
        stored.check_bounds(LoadBounds::default())?;
        Ok(stored)
    }
}

fn take<'a>(bytes: &mut &'a [u8], length: usize) -> Result<&'a [u8], JournalStoreError> {
    if length > bytes.len() {
        return Err(JournalStoreError::Invalid);
    }
    let (value, rest) = bytes.split_at(length);
    *bytes = rest;
    Ok(value)
}
fn number(bytes: &mut &[u8]) -> Result<u64, JournalStoreError> {
    Ok(u64::from_le_bytes(
        take(bytes, 8)?.try_into().map_err(|_| JournalStoreError::Invalid)?,
    ))
}

#[async_trait]
impl JournalStore for NativeJournalStore {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        let _lock = self.lock(id).await?;
        let stored = self.read(id).await?;
        stored.check_bounds(bounds)?;
        self.directory
            .sync()
            .await
            .map_err(|_| JournalStoreError::Unavailable)?;
        Ok(JournalLoad {
            cursor: stored.cursor,
            snapshot: stored.snapshot,
            events: stored.events,
        })
    }

    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        if event.is_empty() || event.len() > MAX_LOAD_BYTES {
            return Err(JournalStoreError::TooLarge);
        }
        let _lock = self.lock(id).await?;
        let mut stored = self.read(id).await?;
        if expected.epoch != stored.cursor.epoch {
            return Err(JournalStoreError::Fenced);
        }
        let hash = *ContentHash::of(event).as_bytes();
        if let Some((sequence, previous)) = stored.last_append
            && sequence == expected.sequence.get()
        {
            return if previous == hash {
                self.directory
                    .sync()
                    .await
                    .map_err(|_| JournalStoreError::Unavailable)?;
                Ok(stored.cursor)
            } else {
                Err(JournalStoreError::ConflictingAppend)
            };
        }
        if expected != stored.cursor {
            return Err(JournalStoreError::Fenced);
        }
        stored.cursor = expected.successor()?;
        stored.events.push(event.to_vec());
        stored.last_append = Some((expected.sequence.get(), hash));
        self.write(id, &stored).await?;
        Ok(stored.cursor)
    }

    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        if snapshot.len() > MAX_LOAD_BYTES {
            return Err(JournalStoreError::TooLarge);
        }
        let _lock = self.lock(id).await?;
        let mut stored = self.read(id).await?;
        if expected != stored.cursor {
            return Err(JournalStoreError::Fenced);
        }
        stored.snapshot = Some(snapshot.to_vec());
        stored.snapshot_sequence = stored.cursor.sequence.get();
        stored.events.clear();
        self.write(id, &stored).await
    }

    async fn put_blob(&self, id: &JournalId, digest: &ContentHash, bytes: &[u8]) -> Result<(), JournalStoreError> {
        self.put_blob_in_epoch(id, None, digest, bytes).await
    }

    async fn get_blob(&self, id: &JournalId, digest: &ContentHash) -> Result<Option<Vec<u8>>, JournalStoreError> {
        self.get_blob_in_epoch(id, None, digest).await
    }

    async fn put_blob_at_epoch(
        &self,
        id: &JournalId,
        epoch: JournalEpoch,
        digest: &ContentHash,
        bytes: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.put_blob_in_epoch(id, Some(epoch), digest, bytes).await
    }

    async fn get_blob_at_epoch(
        &self,
        id: &JournalId,
        epoch: JournalEpoch,
        digest: &ContentHash,
    ) -> Result<Option<Vec<u8>>, JournalStoreError> {
        self.get_blob_in_epoch(id, Some(epoch), digest).await
    }
}
