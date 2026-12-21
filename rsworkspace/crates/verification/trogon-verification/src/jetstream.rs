use self::constants::{MAX_RECORD, PREFIX, STREAM};
mod constants;
mod evidence;
mod guard;

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{
    self,
    message::StreamMessage,
    object_store::ObjectStore,
    stream::{Config, DiscardPolicy, Info, PersistenceMode, RawMessageErrorKind, RetentionPolicy, StorageType, Stream},
};
use trogon_nats::MAX_SUBJECT_BYTES;

use crate::{AppendError, Journal, Stored, valid_token};
pub use evidence::Evidence;

#[derive(Clone)]
pub struct JetStreamJournal {
    js: jetstream::Context,
    stream: Stream,
    bucket: ObjectStore,
    observed: Arc<AtomicU64>,
}

impl JetStreamJournal {
    /// Bootstrap a new environment with operator privileges. Persist the returned incarnation for reconnects.
    pub async fn open(client: async_nats::Client, replicas: usize) -> Result<Self> {
        Self::connect(client, replicas, None).await
    }

    /// Open an existing environment without recreating missing storage.
    pub async fn resume(client: async_nats::Client, replicas: usize, incarnation: &str) -> Result<Self> {
        Self::connect(client, replicas, Some(incarnation)).await
    }

    async fn connect(client: async_nats::Client, replicas: usize, expected: Option<&str>) -> Result<Self> {
        ensure!(matches!(replicas, 1 | 3), "use one local or three shared replicas");
        let js = jetstream::new(client);
        let stream = if expected.is_none() {
            js.get_or_create_stream(Config {
                name: STREAM.into(),
                subjects: vec![format!("{PREFIX}.*.*.*")],
                storage: StorageType::File,
                retention: RetentionPolicy::Limits,
                num_replicas: replicas,
                max_messages: 1_000_000,
                max_bytes: 256 << 20,
                max_message_size: (MAX_RECORD + 1024) as i32,
                discard: DiscardPolicy::New,
                deny_purge: true,
                deny_delete: true,
                ..Config::default()
            })
            .await?
        } else {
            js.get_stream(STREAM).await?
        };
        let info = stream.cached_info();
        validate(info, replicas)?;
        ensure!(
            expected.is_none_or(|id| id == info.created.to_string()),
            "verification journal incarnation changed"
        );
        let observed = Arc::new(AtomicU64::new(info.state.last_sequence));
        guard::verify(&js, replicas, expected.is_none()).await?;
        let bucket = evidence::open(&js, replicas, expected.is_none()).await?;
        let journal = Self {
            js,
            stream,
            bucket,
            observed,
        };
        journal.verify().await?;
        Ok(journal)
    }

    pub fn incarnation(&self) -> String {
        self.stream.cached_info().created.to_string()
    }

    /// A change detector for projections. Only a complete replay authorizes commands.
    pub async fn project_head(&self, project: &str) -> Result<u64> {
        ensure!(valid_token(project), "invalid verification project");
        self.verify().await?;
        let filter = format!("{PREFIX}.{project}.*.*");
        match self.stream.get_last_raw_message_by_subject(&filter).await {
            Ok(message) => Ok(message.sequence),
            Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => Ok(0),
            Err(error) => Err(error.into()),
        }
    }

    /// Confirm one append against an already verified project prefix.
    #[cfg(feature = "scheduler-target")]
    pub(crate) async fn confirm_append(&self, project: &str, previous: u64, sequence: u64) -> Result<Stored> {
        ensure!(valid_token(project) && sequence > previous, "invalid project receipt");
        let prefix = format!("{PREFIX}.{project}.");
        let filter = format!("{prefix}*.*");
        let message = self.stream.get_last_raw_message_by_subject(&filter).await?;
        ensure!(message.sequence == sequence, "project changed during submission");
        self.observed.fetch_max(sequence, Ordering::Relaxed);
        self.verify().await?;
        decode(&prefix, &filter, previous, &message)
    }

    async fn verify(&self) -> Result<()> {
        let previous = self.observed.load(Ordering::Relaxed);
        let raw: serde_json::Value = self.js.request(format!("STREAM.INFO.{STREAM}"), &()).await?;
        ensure!(
            raw.get("error").is_none() && raw["config"].get("allow_batched").is_none_or(|value| value == false),
            "missing journal metadata or unsupported batch publishing"
        );
        let info: Info = serde_json::from_value(raw)?;
        let original = self.stream.cached_info();
        validate(&info, original.config.num_replicas)?;
        ensure!(
            info.created == original.created && info.state.last_sequence >= previous,
            "verification journal was replaced or rolled back"
        );
        self.observed.fetch_max(info.state.last_sequence, Ordering::Relaxed);
        Ok(())
    }
}

fn require_leader_reads(cfg: &Config) -> Result<()> {
    ensure!(
        !cfg.allow_direct,
        "disable allow_direct on {} before resuming verification",
        cfg.name
    );
    ensure!(
        !cfg.mirror_direct,
        "disable mirror_direct on {} before resuming verification",
        cfg.name
    );
    Ok(())
}

fn validate(info: &Info, replicas: usize) -> Result<()> {
    let cfg = &info.config;
    require_leader_reads(cfg)?;
    ensure!(
        cfg.name == STREAM
            && cfg.subjects == [format!("{PREFIX}.*.*.*")]
            && cfg.storage == StorageType::File
            && cfg.num_replicas == replicas
            && cfg.persist_mode != Some(PersistenceMode::Async)
            && !cfg.no_ack
            && !cfg.sealed,
        "incompatible verification journal identity or durability"
    );
    ensure!(
        cfg.retention == RetentionPolicy::Limits
            && cfg.discard == DiscardPolicy::New
            && cfg.max_bytes > 0
            && cfg.max_messages > 0
            && cfg.max_messages_per_subject <= 0
            && cfg.max_age.is_zero()
            && !cfg.allow_message_ttl
            && !cfg.allow_rollup
            && cfg.deny_delete
            && cfg.deny_purge,
        "verification journal permits loss of retained decisions"
    );
    ensure!(
        cfg.sources.is_none()
            && cfg.mirror.is_none()
            && cfg.subject_transform.is_none()
            && cfg.republish.is_none()
            && !cfg.allow_message_schedules
            && !cfg.allow_message_counter
            && !cfg.allow_atomic_publish,
        "unexpected ingestion path for verification journal"
    );
    let state = &info.state;
    ensure!(
        state.messages == state.last_sequence && state.first_sequence <= 1 && state.deleted_count.unwrap_or(0) == 0,
        "verification journal has lost records"
    );
    Ok(())
}

impl Journal for JetStreamJournal {
    async fn read(&self, project: &str) -> Result<Vec<Stored>> {
        ensure!(valid_token(project), "invalid verification project");
        self.verify().await?;
        let prefix = format!("{PREFIX}.{project}.");
        let filter = format!("{prefix}*.*");
        let head = match self.stream.get_last_raw_message_by_subject(&filter).await {
            Ok(head) => head,
            Err(e) if e.kind() == RawMessageErrorKind::NoMessageFound => {
                self.verify().await?;
                return Ok(vec![]);
            }
            Err(e) => return Err(e.into()),
        };
        let mut previous = 0_u64;
        let mut records = Vec::new();
        loop {
            let message = self
                .stream
                .get_first_raw_message_by_subject(&filter, previous + 1)
                .await?;
            ensure!(
                message.sequence > previous && message.sequence <= head.sequence,
                "invalid project prefix"
            );
            let record = decode(&prefix, &filter, previous, &message)?;
            previous = message.sequence;
            records.push(record);
            if previous == head.sequence {
                ensure!(
                    message.subject == head.subject && message.payload == head.payload,
                    "project head changed during replay"
                );
                break;
            }
        }
        self.observed.fetch_max(head.sequence, Ordering::Relaxed);
        self.verify().await?;
        Ok(records)
    }

    async fn append(
        &self,
        project: &str,
        kind: &str,
        key: &str,
        head: u64,
        bytes: Vec<u8>,
    ) -> Result<u64, AppendError> {
        if ![project, kind, key].into_iter().all(valid_token) || bytes.is_empty() || bytes.len() > MAX_RECORD {
            return Err(AppendError::Unavailable(
                "invalid journal address or record size".into(),
            ));
        }
        let subject = format!("{PREFIX}.{project}.{kind}.{key}");
        if subject.len() > MAX_SUBJECT_BYTES {
            return Err(AppendError::Unavailable("journal address exceeds subject limit".into()));
        }
        self.verify()
            .await
            .map_err(|e| AppendError::Unavailable(e.to_string()))?;
        let filter = format!("{PREFIX}.{project}.*.*");
        let sequence = guard::publish(&self.js, STREAM, subject, &filter, head, bytes).await?;
        self.observed.fetch_max(sequence, Ordering::Relaxed);
        Ok(sequence)
    }
}

fn decode(prefix: &str, filter: &str, previous: u64, message: &StreamMessage) -> Result<Stored> {
    let (kind, key) = message
        .subject
        .strip_prefix(prefix)
        .and_then(|suffix| suffix.split_once('.'))
        .context("outside project journal")?;
    ensure!(
        valid_token(kind) && valid_token(key),
        "invalid retained journal subject"
    );
    let headers = &message.headers;
    ensure!(
        headers
            .get("Nats-Expected-Stream")
            .is_some_and(|h| h.as_str() == STREAM)
            && headers
                .get(constants::FILTER_HEADER)
                .is_some_and(|h| h.as_str() == filter)
            && headers
                .get("Nats-Expected-Last-Subject-Sequence")
                .is_some_and(|h| h.as_str().parse::<u64>() == Ok(previous)),
        "missing or incorrect guard in retained project history"
    );
    Ok(Stored {
        kind: kind.into(),
        key: key.into(),
        sequence: message.sequence,
        bytes: message.payload.to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirror_direct_alone_is_incompatible_with_leader_reads() {
        let cfg = Config {
            mirror_direct: true,
            ..Config::default()
        };
        assert!(require_leader_reads(&cfg).is_err());
    }
}
