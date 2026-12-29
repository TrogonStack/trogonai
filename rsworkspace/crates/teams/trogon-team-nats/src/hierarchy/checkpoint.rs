//! Shared restartable hierarchy feed checkpoint helpers.
//!
//! Bounded page replay and KV compare-and-set checkpoints bind the events
//! stream and `RESOURCE_HIERARCHY` incarnations. Each feed supplies its own
//! version string and key scope so Project lifecycle and Agent placement never
//! share a cursor.

use async_nats::jetstream::{self, kv};
use trogon_decider_nats::projector::{
    CatchUpError, CatchUpOutcome, CheckpointSequence, ProjectionApply, ProjectionCheckpointStore,
};
use trogon_decider_nats::{SubjectScope, read_stream_range, require_protected_history};
use trogon_nats::jetstream::JetStreamKeyValueUpdate;

use crate::authority::Authority;

use super::exact_id;

pub(super) const PAGE_SIZE: u64 = 128;
pub(super) const CONFLICT_RETRIES: u32 = 3;

/// Durable catch-up position for one tenant's hierarchy owner feed.
#[derive(Debug, thiserror::Error)]
pub enum CheckpointError {
    #[error("hierarchy checkpoint bucket: {0}")]
    Bucket(String),
    #[error("hierarchy checkpoint conflict limit reached")]
    Contended,
    #[error("invalid history range or checkpoint beyond the stream tail")]
    Range,
    #[error("hierarchy checkpoint value is not a bound sequence")]
    Malformed,
    #[error("hierarchy checkpoint metadata does not match the live streams")]
    WrongMetadata,
    #[error("hierarchy source streams were replaced or lost retention guarantees")]
    Replaced,
}

pub(super) struct CheckpointRecord {
    events_created: String,
    hierarchy_created: String,
    sequence: u64,
}

impl CheckpointRecord {
    pub(super) fn encode(&self, version: &str) -> bytes::Bytes {
        format!(
            "{version}\n{}\n{}\n{}",
            self.events_created, self.hierarchy_created, self.sequence
        )
        .into()
    }

    fn decode(value: &[u8], version: &str) -> Result<Self, CheckpointError> {
        let text = std::str::from_utf8(value).map_err(|_| CheckpointError::Malformed)?;
        let mut lines = text.lines();
        let found = lines.next().ok_or(CheckpointError::Malformed)?;
        if found != version {
            return Err(CheckpointError::Malformed);
        }
        let events_created = lines.next().ok_or(CheckpointError::Malformed)?.to_owned();
        let hierarchy_created = lines.next().ok_or(CheckpointError::Malformed)?.to_owned();
        let sequence = lines
            .next()
            .ok_or(CheckpointError::Malformed)?
            .parse::<u64>()
            .map_err(|_| CheckpointError::Malformed)?;
        if sequence == 0 || lines.next().is_some() || events_created.is_empty() || hierarchy_created.is_empty() {
            return Err(CheckpointError::Malformed);
        }
        Ok(Self {
            events_created,
            hierarchy_created,
            sequence,
        })
    }
}

pub(super) struct KvCheckpoint {
    pub(super) bucket: Authority,
    pub(super) key: String,
    version: &'static str,
    events_created: String,
    hierarchy_created: String,
}

impl KvCheckpoint {
    pub(super) fn new(
        bucket: Authority,
        key: impl Into<String>,
        version: &'static str,
        events_created: impl Into<String>,
        hierarchy_created: impl Into<String>,
    ) -> Self {
        Self {
            bucket,
            key: key.into(),
            version,
            events_created: events_created.into(),
            hierarchy_created: hierarchy_created.into(),
        }
    }

    pub(super) async fn catch_up<A: ProjectionApply>(
        &self,
        stream: &jetstream::stream::Stream,
        hierarchy: &Authority,
        scope: &SubjectScope,
        mut apply: A,
    ) -> Result<CatchUpOutcome, CatchUpError<CheckpointError, A::Error>> {
        let mut checkpoint = self.load().await.map_err(CatchUpError::LoadCheckpoint)?;
        let tail = self
            .require_live(stream, hierarchy, scope)
            .await
            .map_err(CatchUpError::LoadCheckpoint)?;
        if checkpoint.as_u64() > tail {
            return Err(CatchUpError::LoadCheckpoint(CheckpointError::Range));
        }
        let mut events_applied = 0;
        while checkpoint.as_u64() < tail {
            let end = checkpoint.as_u64().saturating_add(PAGE_SIZE).min(tail);
            let events = read_stream_range(stream, checkpoint.next_from_sequence(), end)
                .await
                .map_err(CatchUpError::Replay)?;
            if events.len() as u64 != end - checkpoint.as_u64() {
                return Err(CatchUpError::LoadCheckpoint(CheckpointError::Range));
            }
            for record in events {
                let sequence = record.stream_position.as_u64();
                if sequence != checkpoint.next_from_sequence() {
                    return Err(CatchUpError::LoadCheckpoint(CheckpointError::Range));
                }
                checkpoint = apply
                    .apply(record)
                    .await
                    .map_err(|source| CatchUpError::Apply { sequence, source })?;
                self.save(checkpoint).await.map_err(CatchUpError::SaveCheckpoint)?;
                events_applied += 1;
            }
        }
        self.require_live(stream, hierarchy, scope)
            .await
            .map_err(CatchUpError::SaveCheckpoint)?;
        Ok(CatchUpOutcome {
            events_applied,
            checkpoint,
            reached_target: true,
        })
    }

    async fn require_live(
        &self,
        stream: &jetstream::stream::Stream,
        hierarchy: &Authority,
        scope: &SubjectScope,
    ) -> Result<u64, CheckpointError> {
        let events = stream.get_info().await.map_err(|_| CheckpointError::Replaced)?;
        if events.created != stream.cached_info().created {
            return Err(CheckpointError::Replaced);
        }
        if require_protected_history(&events.config).is_err()
            || events.config.subjects != [scope.pattern()]
            || !crate::profile::isolated(&events.config)
        {
            return Err(CheckpointError::Replaced);
        }
        if events.state.messages != events.state.last_sequence {
            return Err(CheckpointError::Range);
        }
        hierarchy.stream_head().await.map_err(|_| CheckpointError::Replaced)?;
        self.bucket.stream_head().await.map_err(|_| CheckpointError::Replaced)?;
        Ok(events.state.last_sequence)
    }

    fn matches_live(&self, record: &CheckpointRecord) -> bool {
        record.events_created == self.events_created && record.hierarchy_created == self.hierarchy_created
    }

    pub(super) fn record(&self, sequence: CheckpointSequence) -> CheckpointRecord {
        CheckpointRecord {
            events_created: self.events_created.clone(),
            hierarchy_created: self.hierarchy_created.clone(),
            sequence: sequence.as_u64(),
        }
    }

    pub(super) fn encode_record(&self, sequence: CheckpointSequence) -> bytes::Bytes {
        self.record(sequence).encode(self.version)
    }
}

impl ProjectionCheckpointStore for KvCheckpoint {
    type Error = CheckpointError;

    async fn load(&self) -> Result<CheckpointSequence, Self::Error> {
        let entry = self
            .bucket
            .read_revision(self.key.as_str())
            .await
            .map_err(|error| CheckpointError::Bucket(error.to_string()))?;
        let Some(entry) = entry else {
            return Ok(CheckpointSequence::NONE);
        };
        if entry.operation != kv::Operation::Put {
            return Err(CheckpointError::Malformed);
        }
        let record = CheckpointRecord::decode(&entry.value, self.version)?;
        if !self.matches_live(&record) {
            return Err(CheckpointError::WrongMetadata);
        }
        Ok(CheckpointSequence::new(record.sequence))
    }

    async fn save(&self, checkpoint: CheckpointSequence) -> Result<(), Self::Error> {
        let payload = self.encode_record(checkpoint);
        for _ in 0..=CONFLICT_RETRIES {
            let current = self
                .bucket
                .read_revision(&self.key)
                .await
                .map_err(|error| CheckpointError::Bucket(error.to_string()))?;
            let revision = match current {
                None => 0,
                Some(entry) if entry.operation == kv::Operation::Put => {
                    let current = CheckpointRecord::decode(&entry.value, self.version)?;
                    if !self.matches_live(&current) {
                        return Err(CheckpointError::WrongMetadata);
                    }
                    if current.sequence >= checkpoint.as_u64() {
                        return Ok(());
                    }
                    entry.revision
                }
                Some(_) => return Err(CheckpointError::Malformed),
            };
            match JetStreamKeyValueUpdate::update(self.bucket.bucket(), self.key.as_str(), payload.clone(), revision)
                .await
            {
                Ok(_) => return Ok(()),
                Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => continue,
                Err(error) => return Err(CheckpointError::Bucket(error.to_string())),
            }
        }
        Err(CheckpointError::Contended)
    }
}

pub(super) fn hex(value: &str) -> String {
    hex::encode(value.as_bytes())
}

pub(super) fn decode_exact_id(token: &str) -> Option<String> {
    let bytes = hex::decode(token).ok()?;
    let value = String::from_utf8(bytes).ok()?;
    (exact_id(&value) && hex(&value) == token).then_some(value)
}
