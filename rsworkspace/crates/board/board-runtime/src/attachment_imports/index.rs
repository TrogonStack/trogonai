use anyhow::{Result, anyhow};
use async_nats::jetstream::kv::{self, CreateErrorKind, Operation, UpdateErrorKind};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use trogon_decider_nats::ensure_bucket;

use super::constants::{INDEX_BUCKET, INDEX_RETRIES};
use crate::tracked_bucket::TrackedBucket;

/// What an index entry holds: only the attachment's retry floor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct IndexEntry {
    pub(crate) floor: u32,
}

/// One parsed index key, `{file_import_id}.{board}.{message}.{attachment}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IndexKey {
    pub(crate) file_import_id: String,
    pub(crate) board: String,
    pub(crate) message: String,
    pub(crate) attachment: String,
}

impl IndexKey {
    pub(crate) fn new(file_import_id: &str, board: &str, message: &str, attachment: &str) -> Self {
        Self {
            file_import_id: file_import_id.to_owned(),
            board: board.to_owned(),
            message: message.to_owned(),
            attachment: attachment.to_owned(),
        }
    }

    pub(crate) fn to_key(&self) -> String {
        format!(
            "{}.{}.{}.{}",
            self.file_import_id, self.board, self.message, self.attachment
        )
    }

    pub(crate) fn parse(key: &str) -> Option<Self> {
        let mut parts = key.split('.');
        let parsed = Self {
            file_import_id: parts.next()?.to_owned(),
            board: parts.next()?.to_owned(),
            message: parts.next()?.to_owned(),
            attachment: parts.next()?.to_owned(),
        };
        if parts.next().is_some()
            || parsed.file_import_id.is_empty()
            || !board_domain::board::valid_board_id(&parsed.board)
            || !crate::valid_message_id(&parsed.message)
            || !crate::attachments::valid_attachment_id(&parsed.attachment)
        {
            return None;
        }
        Some(parsed)
    }
}

pub(crate) enum FloorWrite {
    Written,
    Unchanged,
}

pub(crate) struct IndexFailure {
    pub(crate) key: IndexKey,
    pub(crate) error: anyhow::Error,
}

#[derive(Default)]
pub(crate) struct IndexScan {
    pub(crate) entries: Vec<(IndexKey, u64, IndexEntry)>,
    pub(crate) failures: Vec<IndexFailure>,
}

impl IndexScan {
    #[cfg(test)]
    pub(crate) fn into_result(self) -> Result<Vec<(IndexKey, u64, IndexEntry)>> {
        if self.failures.is_empty() {
            Ok(self.entries)
        } else {
            Err(scan_error("attachment import index read failed", &self.failures))
        }
    }
}

pub(crate) fn scan_error(context: &str, failures: &[IndexFailure]) -> anyhow::Error {
    let details = failures
        .iter()
        .map(|failure| format!("{}: {:#}", failure.key.to_key(), failure.error))
        .collect::<Vec<_>>()
        .join("; ");
    anyhow!("{context}: {details}")
}

/// The tenant-wide index of attachments waiting for an import outcome.
#[derive(Clone)]
pub(crate) struct AttachmentIndex {
    bucket: Arc<kv::Store>,
    keys: TrackedBucket,
}

impl AttachmentIndex {
    pub(crate) async fn open(js: &async_nats::jetstream::Context) -> Result<Self> {
        let bucket = ensure_bucket(
            js,
            kv::Config {
                bucket: INDEX_BUCKET.into(),
                history: 1,
                ..Default::default()
            },
        )
        .await?;
        let bucket = Arc::new(bucket);
        Ok(Self {
            keys: TrackedBucket::new(bucket.clone()),
            bucket,
        })
    }

    pub(crate) async fn get(&self, key: &IndexKey) -> Result<Option<(u64, IndexEntry)>> {
        let Some(entry) = live_entry(self.bucket.entry(key.to_key()).await?) else {
            return Ok(None);
        };
        Ok(Some((entry.revision, serde_json::from_slice(&entry.value)?)))
    }

    /// Creates the entry, or raises its floor only when the new floor is
    /// higher. A stale step writes nothing.
    pub(crate) async fn write_floor(&self, key: &IndexKey, floor: u32) -> Result<FloorWrite> {
        let value = serde_json::to_vec(&IndexEntry { floor })?;
        for _ in 0..INDEX_RETRIES {
            let entry = self.bucket.entry(key.to_key()).await?;
            let Some(entry) = live_entry(entry) else {
                match self.bucket.create(key.to_key(), value.clone().into()).await {
                    Ok(_) => return Ok(FloorWrite::Written),
                    Err(error) if error.kind() == CreateErrorKind::AlreadyExists => continue,
                    Err(error) => return Err(error.into()),
                }
            };
            let stored: IndexEntry = serde_json::from_slice(&entry.value)?;
            if floor <= stored.floor {
                return Ok(FloorWrite::Unchanged);
            }
            match self
                .bucket
                .update(key.to_key(), value.clone().into(), entry.revision)
                .await
            {
                Ok(_) => return Ok(FloorWrite::Written),
                Err(error) if error.kind() == UpdateErrorKind::WrongLastRevision => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(anyhow!("attachment import index write kept conflicting"))
    }

    /// Deletes only when the revision is the one the caller read. A mismatch
    /// means another step wrote the entry, so the caller rereads and decides
    /// again; this never deletes a newer entry.
    pub(crate) async fn delete_at(&self, key: &IndexKey, revision: u64) -> Result<bool> {
        match self.bucket.delete_expect_revision(key.to_key(), Some(revision)).await {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == UpdateErrorKind::WrongLastRevision => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    /// Reads the entry again and deletes it under the revision just read,
    /// retrying when a concurrent writer won the race.
    pub(crate) async fn delete_current(&self, key: &IndexKey) -> Result<bool> {
        for _ in 0..INDEX_RETRIES {
            let Some((revision, _)) = self.get(key).await? else {
                return Ok(false);
            };
            if self.delete_at(key, revision).await? {
                return Ok(true);
            }
        }
        Err(anyhow!("attachment import index delete kept conflicting"))
    }

    pub(crate) async fn scan(&self, file_import_id: Option<&str>) -> Result<IndexScan> {
        let mut scan = IndexScan::default();
        for key in self.keys.live_keys().await? {
            let Some(parsed) = IndexKey::parse(&key) else {
                continue;
            };
            if file_import_id.is_some_and(|file_import_id| parsed.file_import_id != file_import_id) {
                continue;
            }
            match self.get(&parsed).await {
                Ok(Some((revision, entry))) => scan.entries.push((parsed, revision, entry)),
                Ok(None) => {}
                Err(error) => scan.failures.push(IndexFailure { key: parsed, error }),
            }
        }
        Ok(scan)
    }

    #[cfg(test)]
    pub(crate) async fn entries(&self) -> Result<Vec<(IndexKey, u64, IndexEntry)>> {
        self.scan(None).await?.into_result()
    }

    pub(crate) async fn delete_where(&self, mut covers: impl FnMut(&IndexKey) -> bool) -> Result<u64> {
        let scan = self.scan(None).await?;
        let mut deleted = 0;
        for (key, _, _) in &scan.entries {
            if covers(key) && self.delete_current(key).await? {
                deleted += 1;
            }
        }
        let failures: Vec<_> = scan
            .failures
            .into_iter()
            .filter(|failure| covers(&failure.key))
            .collect();
        if failures.is_empty() {
            Ok(deleted)
        } else {
            Err(scan_error("attachment import index delete failed", &failures))
        }
    }
}

fn live_entry(entry: Option<kv::Entry>) -> Option<kv::Entry> {
    entry.filter(|entry| entry.operation == Operation::Put)
}

#[cfg(test)]
mod tests;
