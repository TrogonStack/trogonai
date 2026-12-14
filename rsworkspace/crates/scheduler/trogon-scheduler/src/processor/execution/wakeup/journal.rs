use std::time::Duration;

use async_nats::jetstream::{self, kv, stream};
use trogon_decider_runtime::{CommandId, StreamPosition};
use trogon_nats::jetstream::is_create_stream_already_exists;

use crate::commands::domain::ScheduleId;

mod record;
pub use record::{PreparedWakeup, WakeupJournalEntry};

pub const WAKEUP_JOURNAL_BUCKET: &str = "SCHEDULER_WAKEUP_JOURNAL_V1";

#[derive(Debug, thiserror::Error)]
pub enum WakeupJournalError {
    #[error("wakeup journal record is invalid")]
    InvalidRecord,
    #[error("wakeup journal backing stream must retain immutable request identities")]
    InvalidConfiguration,
    #[error("wakeup journal receipt contradicts its original request")]
    InconsistentReceipt,
    #[error("wakeup journal backend is unavailable")]
    Backend(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl WakeupJournalError {
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Backend(_))
    }
    fn backend(source: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Backend(Box::new(source))
    }
}

pub trait WakeupAppendJournal: Send + Sync {
    fn load(
        &self,
        command_id: CommandId,
        schedule_id: &ScheduleId,
    ) -> impl std::future::Future<Output = Result<Option<WakeupJournalEntry>, WakeupJournalError>> + Send;
    fn prepare(
        &self,
        prepared: PreparedWakeup,
    ) -> impl std::future::Future<Output = Result<WakeupJournalEntry, WakeupJournalError>> + Send;
    fn confirm(
        &self,
        entry: &WakeupJournalEntry,
        position: StreamPosition,
    ) -> impl std::future::Future<Output = Result<WakeupJournalEntry, WakeupJournalError>> + Send;
}

#[derive(Debug, Clone)]
pub struct JetStreamWakeupJournal {
    bucket: kv::Store,
}

impl JetStreamWakeupJournal {
    pub async fn open(js: &jetstream::Context) -> Result<Self, WakeupJournalError> {
        let desired = journal_stream_config();
        let backing = match js.create_stream(desired).await {
            Ok(backing) => backing,
            Err(error) if is_create_stream_already_exists(&error) => js
                .get_stream(format!("KV_{WAKEUP_JOURNAL_BUCKET}"))
                .await
                .map_err(WakeupJournalError::backend)?,
            Err(error) => return Err(WakeupJournalError::backend(error)),
        };
        validate_config(&backing.cached_info().config)?;
        let bucket = js
            .get_key_value(WAKEUP_JOURNAL_BUCKET)
            .await
            .map_err(WakeupJournalError::backend)?;
        Ok(Self { bucket })
    }

    async fn required(&self, prepared: &PreparedWakeup) -> Result<WakeupJournalEntry, WakeupJournalError> {
        self.load(prepared.command_id(), prepared.request().stream_id)
            .await?
            .ok_or(WakeupJournalError::InvalidRecord)
    }
}

fn journal_stream_config() -> stream::Config {
    stream::Config {
        name: format!("KV_{WAKEUP_JOURNAL_BUCKET}"),
        subjects: vec![format!("$KV.{WAKEUP_JOURNAL_BUCKET}.>")],
        storage: stream::StorageType::File,
        retention: stream::RetentionPolicy::Limits,
        discard: stream::DiscardPolicy::New,
        max_messages: -1,
        max_messages_per_subject: 1,
        max_bytes: -1,
        max_age: Duration::ZERO,
        deny_delete: true,
        deny_purge: true,
        ..Default::default()
    }
}

fn validate_config(config: &stream::Config) -> Result<(), WakeupJournalError> {
    let desired = journal_stream_config();
    if config.name != desired.name
        || config.subjects != desired.subjects
        || config.storage != stream::StorageType::File
        || config.retention != stream::RetentionPolicy::Limits
        || config.discard != stream::DiscardPolicy::New
        || config.discard_new_per_subject
        || config.max_age != Duration::ZERO
        || config.max_messages >= 0
        || config.max_bytes >= 0
        || config.max_messages_per_subject != 1
        || config.allow_rollup
        || config.allow_direct
        || !config.deny_delete
        || !config.deny_purge
        || config.sealed
        || config.allow_message_ttl
        || config.subject_delete_marker_ttl.is_some()
        || config.mirror.is_some()
        || config.sources.is_some()
        || config.republish.is_some()
        || config.subject_transform.is_some()
    {
        return Err(WakeupJournalError::InvalidConfiguration);
    }
    Ok(())
}

impl WakeupAppendJournal for JetStreamWakeupJournal {
    async fn load(
        &self,
        command_id: CommandId,
        schedule_id: &ScheduleId,
    ) -> Result<Option<WakeupJournalEntry>, WakeupJournalError> {
        let key = command_id.to_string();
        let Some(entry) = self
            .bucket
            .entry(key.clone())
            .await
            .map_err(WakeupJournalError::backend)?
        else {
            return Ok(None);
        };
        if entry.operation != kv::Operation::Put || entry.key != key || entry.bucket != WAKEUP_JOURNAL_BUCKET {
            return Err(WakeupJournalError::InvalidRecord);
        }
        WakeupJournalEntry::decode(&entry.value, entry.revision, command_id, schedule_id).map(Some)
    }

    async fn prepare(&self, prepared: PreparedWakeup) -> Result<WakeupJournalEntry, WakeupJournalError> {
        let pending = WakeupJournalEntry::new(prepared.clone(), 1, None)?;
        let bytes = pending.encode()?;
        // KV create can resurrect tombstones. A zero-revision compare cannot.
        match self
            .bucket
            .update(prepared.command_id().to_string(), bytes.into(), 0)
            .await
        {
            Ok(revision) => WakeupJournalEntry::new(prepared, revision, None),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => self.required(&prepared).await,
            Err(error) => Err(WakeupJournalError::backend(error)),
        }
    }

    async fn confirm(
        &self,
        entry: &WakeupJournalEntry,
        position: StreamPosition,
    ) -> Result<WakeupJournalEntry, WakeupJournalError> {
        if let Some(confirmed) = entry.confirmed() {
            return if confirmed == position {
                Ok(entry.clone())
            } else {
                Err(WakeupJournalError::InconsistentReceipt)
            };
        }
        let confirmed = WakeupJournalEntry::new(entry.prepared().clone(), entry.revision(), Some(position))?;
        let bytes = confirmed.encode()?;
        match self
            .bucket
            .update(
                entry.prepared().command_id().to_string(),
                bytes.into(),
                entry.revision(),
            )
            .await
        {
            Ok(revision) => WakeupJournalEntry::new(entry.prepared().clone(), revision, Some(position)),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => {
                let winner = self.required(entry.prepared()).await?;
                if winner.prepared() == entry.prepared() && winner.confirmed() == Some(position) {
                    Ok(winner)
                } else {
                    Err(WakeupJournalError::InconsistentReceipt)
                }
            }
            Err(error) => Err(WakeupJournalError::backend(error)),
        }
    }
}

#[cfg(test)]
mod tests;
