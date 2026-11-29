use async_nats::HeaderMap;
use async_nats::header::{NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, NATS_EXPECTED_STREAM};
use async_nats::jetstream::consumer::{DeliverPolicy, pull};
use async_nats::jetstream::context::{PublishError, PublishErrorKind};
use async_nats::jetstream::stream::{LastRawMessageErrorKind, Stream};
use async_nats::jetstream::{self, Context, ErrorCode};
use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt;
use trogonai_harness_host::journal::{
    JournalCursor, JournalEpoch, JournalId, JournalLoad, JournalStore, JournalStoreError, LoadBounds,
};
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::hex;

use crate::JournalStreamConfig;
use crate::constants::{
    BLOB_TOKEN, EVENT_TOKEN, EXPECTED_LAST_SUBJECT_SEQUENCE_SUBJECT, FENCE_TOKEN, MAX_ATTEMPTS, RECORD_OVERHEAD_BYTES,
    SEQUENCE_HEADER, SNAPSHOT_TOKEN, TAIL_READ_TIMEOUT,
};
use crate::record::{self, Head, Retry};

/// A [`JournalStore`] on one JetStream stream incarnation.
#[derive(Debug, Clone)]
pub struct JetStreamJournalStore {
    context: Context,
    stream: Stream,
    config: JournalStreamConfig,
    max_record_bytes: usize,
}

/// The subjects of one journal.
struct Subjects {
    base: String,
    records: String,
    event: String,
    snapshot: String,
    fence: String,
}

impl Subjects {
    fn new(base: String) -> Self {
        Self {
            records: format!("{base}.*"),
            event: format!("{base}.{EVENT_TOKEN}"),
            snapshot: format!("{base}.{SNAPSHOT_TOKEN}"),
            fence: format!("{base}.{FENCE_TOKEN}"),
            base,
        }
    }

    fn blob(&self, digest: &ContentHash) -> String {
        format!("{}.{BLOB_TOKEN}.{digest}", self.base)
    }
}

/// What the server checks before storing a write.
enum Guard {
    /// The last record on the journal's record wildcard is at this stream
    /// sequence, or there is none for zero.
    Records(u64),
    /// Nothing is stored on the published subject yet.
    Absent,
}

/// Why a publish did not land.
enum Refused {
    /// Another record landed first; read the head again.
    Moved,
    Store(JournalStoreError),
}

/// What a guarded write does with the head it read.
enum Step<T> {
    /// Nothing to write: the operation is already done.
    Done(T),
    /// Publish `payload` on `subject`, guarded on the head, then answer `then`.
    Write {
        subject: String,
        headers: HeaderMap,
        payload: Bytes,
        then: T,
    },
}

/// The last message on a subject.
struct Stored {
    sequence: u64,
    subject: String,
    headers: HeaderMap,
    payload: Bytes,
}

impl JetStreamJournalStore {
    /// Opens the store on an existing stream that binds the configured
    /// subjects. A sealed stream is a retired incarnation, so it is fenced.
    pub async fn open(context: Context, config: JournalStreamConfig) -> Result<Self, JournalStoreError> {
        let stream = context
            .get_stream(config.stream().as_str())
            .await
            .map_err(|_| JournalStoreError::Unavailable)?;
        let info = &stream.cached_info().config;
        if info.sealed {
            return Err(JournalStoreError::Fenced);
        }
        if !info.subjects.contains(&config.stream_subjects()) {
            return Err(JournalStoreError::Invalid);
        }
        let max_record_bytes = context
            .client()
            .server_info()
            .max_payload
            .saturating_sub(RECORD_OVERHEAD_BYTES);
        Ok(Self {
            context,
            stream,
            config,
            max_record_bytes,
        })
    }

    /// Creates the stream if it is missing, then opens the store on it.
    pub async fn create(
        context: Context,
        config: JournalStreamConfig,
        replicas: usize,
    ) -> Result<Self, JournalStoreError> {
        context
            .get_or_create_stream(config.stream_config(replicas))
            .await
            .map_err(|_| JournalStoreError::Unavailable)?;
        Self::open(context, config).await
    }

    /// Advances the writer epoch of `id`, fencing every older writer, its
    /// retries and its checkpoints, without losing the durable prefix.
    pub async fn takeover(&self, id: &JournalId) -> Result<JournalCursor, JournalStoreError> {
        let subjects = self.subjects(id);
        let (cursor, _) = self
            .guarded(&subjects, |head| {
                let cursor = JournalCursor {
                    epoch: head.cursor.epoch.successor()?,
                    ..head.cursor
                };
                Ok(Step::Write {
                    subject: subjects.fence.clone(),
                    headers: record::headers(cursor, head.retry),
                    payload: Bytes::new(),
                    then: cursor,
                })
            })
            .await?;
        Ok(cursor)
    }

    fn subjects(&self, id: &JournalId) -> Subjects {
        Subjects::new(format!(
            "{}.{}",
            self.config.subject_prefix(),
            hex::encode(id.as_str().as_bytes())
        ))
    }

    async fn last(&self, subject: &str) -> Result<Option<Stored>, JournalStoreError> {
        match self.stream.get_last_raw_message_by_subject(subject).await {
            Ok(message) => Ok(Some(Stored {
                sequence: message.sequence,
                subject: message.subject.to_string(),
                headers: message.headers,
                payload: message.payload,
            })),
            Err(error) if error.kind() == LastRawMessageErrorKind::NoMessageFound => Ok(None),
            Err(_) => Err(JournalStoreError::Unavailable),
        }
    }

    /// The head and the record it was read from, in one read.
    async fn head_record(&self, subjects: &Subjects) -> Result<(Head, Option<Stored>), JournalStoreError> {
        match self.last(&subjects.records).await? {
            Some(stored) => Ok((Head::from_record(stored.sequence, &stored.headers)?, Some(stored))),
            None => Ok((Head::empty(), None)),
        }
    }

    async fn head(&self, subjects: &Subjects) -> Result<Head, JournalStoreError> {
        Ok(self.head_record(subjects).await?.0)
    }

    /// The head of `id`, if `epoch` is its current writer epoch.
    async fn head_at(&self, subjects: &Subjects, epoch: JournalEpoch) -> Result<Head, JournalStoreError> {
        let head = self.head(subjects).await?;
        if head.cursor.epoch != epoch {
            return Err(JournalStoreError::Fenced);
        }
        Ok(head)
    }

    /// Reads the head, lets `plan` decide on it, and publishes what it asks
    /// for guarded on that head, reading again whenever another record lands
    /// first. Answers the plan's value and, for a write, its stream sequence.
    async fn guarded<T>(
        &self,
        subjects: &Subjects,
        plan: impl Fn(&Head) -> Result<Step<T>, JournalStoreError>,
    ) -> Result<(T, Option<u64>), JournalStoreError> {
        for _ in 0..MAX_ATTEMPTS {
            let head = self.head(subjects).await?;
            let (subject, headers, payload, then) = match plan(&head)? {
                Step::Done(value) => return Ok((value, None)),
                Step::Write {
                    subject,
                    headers,
                    payload,
                    then,
                } => (subject, headers, payload, then),
            };
            match self
                .publish(subjects, subject, headers, Guard::Records(head.guard), payload)
                .await
            {
                Ok(sequence) => return Ok((then, Some(sequence))),
                Err(Refused::Moved) => {}
                Err(Refused::Store(error)) => return Err(error),
            }
        }
        Err(JournalStoreError::Unavailable)
    }

    async fn publish(
        &self,
        subjects: &Subjects,
        subject: String,
        mut headers: HeaderMap,
        guard: Guard,
        payload: Bytes,
    ) -> Result<u64, Refused> {
        if payload.len() > self.max_record_bytes {
            return Err(Refused::Store(JournalStoreError::Invalid));
        }
        headers.insert(NATS_EXPECTED_STREAM, self.config.stream().as_str());
        match guard {
            Guard::Records(sequence) => {
                headers.insert(NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, sequence.to_string().as_str());
                headers.insert(EXPECTED_LAST_SUBJECT_SEQUENCE_SUBJECT, subjects.records.as_str());
            }
            Guard::Absent => headers.insert(NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, "0"),
        }
        let ack = self
            .context
            .publish_with_headers(subject, headers, payload)
            .await
            .map_err(refusal)?
            .await
            .map_err(refusal)?;
        Ok(ack.sequence)
    }

    async fn tail(
        &self,
        subjects: &Subjects,
        after: u64,
        first: u64,
        count: usize,
        mut budget: usize,
    ) -> Result<Option<Vec<Vec<u8>>>, JournalStoreError> {
        let consumer = self
            .stream
            .create_consumer(pull::OrderedConfig {
                filter_subject: subjects.event.clone(),
                deliver_policy: DeliverPolicy::ByStartSequence {
                    start_sequence: after + 1,
                },
                ..Default::default()
            })
            .await
            .map_err(|_| JournalStoreError::Unavailable)?;
        if consumer.cached_info().num_pending < count as u64 {
            // A checkpoint purged part of the tail after the head was read.
            return Ok(None);
        }
        let mut messages = consumer.messages().await.map_err(|_| JournalStoreError::Unavailable)?;
        let mut events = Vec::with_capacity(count);
        for offset in 0..count as u64 {
            let message = tokio::time::timeout(TAIL_READ_TIMEOUT, messages.next())
                .await
                .map_err(|_| JournalStoreError::Unavailable)?
                .ok_or(JournalStoreError::Unavailable)?
                .map_err(|_| JournalStoreError::Unavailable)?;
            let sequence = message
                .headers
                .as_ref()
                .and_then(|headers| headers.get(SEQUENCE_HEADER))
                .and_then(|value| value.as_str().parse::<u64>().ok());
            if sequence != Some(first + offset) {
                // A checkpoint purged part of the tail after the head was read.
                return Ok(None);
            }
            budget = budget
                .checked_sub(message.payload.len())
                .ok_or(JournalStoreError::TooLarge)?;
            events.push(Vec::from(message.payload.clone()));
        }
        Ok(Some(events))
    }

    async fn try_load(
        &self,
        subjects: &Subjects,
        bounds: LoadBounds,
    ) -> Result<Option<JournalLoad>, JournalStoreError> {
        let (head, last) = self.head_record(subjects).await?;
        // Right after a checkpoint the head is the snapshot itself.
        let snapshot = match last {
            Some(stored) if stored.subject == subjects.snapshot => Some(stored),
            _ => self.last(&subjects.snapshot).await?,
        };
        let (after, covered, snapshot) = match snapshot {
            Some(stored) => (
                stored.sequence,
                record::cursor(&stored.headers)?.sequence.get(),
                Some(stored.payload),
            ),
            None => (0, 0, None),
        };
        if after > head.guard {
            // A checkpoint landed after the head was read.
            return Ok(None);
        }
        let count = head
            .cursor
            .sequence
            .get()
            .checked_sub(covered)
            .ok_or(JournalStoreError::Unavailable)?;
        let count = usize::try_from(count).map_err(|_| JournalStoreError::TooLarge)?;
        let snapshot_bytes = snapshot.as_ref().map_or(0, Bytes::len);
        if count > bounds.events() || snapshot_bytes > bounds.bytes() {
            return Err(JournalStoreError::TooLarge);
        }
        let events = if count == 0 {
            Vec::new()
        } else {
            let budget = bounds.bytes() - snapshot_bytes;
            let Some(events) = self.tail(subjects, after, covered + 1, count, budget).await? else {
                return Ok(None);
            };
            events
        };
        Ok(Some(JournalLoad {
            cursor: head.cursor,
            snapshot: snapshot.map(Vec::from),
            events,
        }))
    }

    async fn checked_blob(
        &self,
        subjects: &Subjects,
        digest: &ContentHash,
    ) -> Result<Option<Vec<u8>>, JournalStoreError> {
        match self.last(&subjects.blob(digest)).await? {
            Some(stored) if ContentHash::of(&stored.payload) == *digest => Ok(Some(Vec::from(stored.payload))),
            Some(_) => Err(JournalStoreError::Unavailable),
            None => Ok(None),
        }
    }
}

/// Classifies a publish failure. A different stream bound to the subject, or
/// a sealed one, means this store's incarnation has been retired.
fn refusal(error: PublishError) -> Refused {
    match error.kind() {
        PublishErrorKind::WrongLastSequence => Refused::Moved,
        PublishErrorKind::MaxPayloadExceeded => Refused::Store(JournalStoreError::Invalid),
        _ => {
            let code = std::error::Error::source(&error)
                .and_then(|source| source.downcast_ref::<jetstream::Error>())
                .map(jetstream::Error::error_code);
            match code {
                Some(ErrorCode::STREAM_NOT_MATCH | ErrorCode::STREAM_SEALED) => {
                    Refused::Store(JournalStoreError::Fenced)
                }
                _ => Refused::Store(JournalStoreError::Unavailable),
            }
        }
    }
}

#[async_trait]
impl JournalStore for JetStreamJournalStore {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        let subjects = self.subjects(id);
        for _ in 0..MAX_ATTEMPTS {
            if let Some(load) = self.try_load(&subjects, bounds).await? {
                return Ok(load);
            }
        }
        Err(JournalStoreError::Unavailable)
    }

    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        let subjects = self.subjects(id);
        let receipt = expected.successor()?;
        let digest = ContentHash::of(event);
        let payload = Bytes::copy_from_slice(event);
        let (receipt, _) = self
            .guarded(&subjects, |head| {
                if expected.epoch != head.cursor.epoch {
                    return Err(JournalStoreError::Fenced);
                }
                if let Some(retry) = head.retry
                    && retry.expected == expected
                {
                    return if retry.digest == digest {
                        Ok(Step::Done(receipt))
                    } else {
                        Err(JournalStoreError::ConflictingAppend)
                    };
                }
                if expected != head.cursor {
                    return Err(JournalStoreError::Fenced);
                }
                Ok(Step::Write {
                    subject: subjects.event.clone(),
                    headers: record::headers(receipt, Some(Retry { expected, digest })),
                    payload: payload.clone(),
                    then: receipt,
                })
            })
            .await?;
        Ok(receipt)
    }

    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        let subjects = self.subjects(id);
        let payload = Bytes::copy_from_slice(snapshot);
        let ((), sequence) = self
            .guarded(&subjects, |head| {
                if head.cursor != expected {
                    return Err(JournalStoreError::Fenced);
                }
                Ok(Step::Write {
                    subject: subjects.snapshot.clone(),
                    headers: record::headers(expected, head.retry),
                    payload: payload.clone(),
                    then: (),
                })
            })
            .await?;
        if let Some(sequence) = sequence {
            // The snapshot is durable, so the records before it can go.
            // A failed purge only leaves records no load reads.
            if let Err(error) = self
                .stream
                .purge()
                .filter(subjects.records.as_str())
                .sequence(sequence)
                .await
            {
                tracing::warn!(%error, "journal tail purge failed after checkpoint");
            }
        }
        Ok(())
    }

    fn max_record_bytes(&self) -> usize {
        self.max_record_bytes
    }

    async fn put_blob(&self, id: &JournalId, digest: &ContentHash, bytes: &[u8]) -> Result<(), JournalStoreError> {
        if ContentHash::of(bytes) != *digest {
            return Err(JournalStoreError::Invalid);
        }
        let subjects = self.subjects(id);
        let blob = Bytes::copy_from_slice(bytes);
        match self
            .publish(&subjects, subjects.blob(digest), HeaderMap::new(), Guard::Absent, blob)
            .await
        {
            // Content addressing makes a blob already stored the same blob.
            Ok(_) | Err(Refused::Moved) => Ok(()),
            Err(Refused::Store(error)) => Err(error),
        }
    }

    async fn get_blob(&self, id: &JournalId, digest: &ContentHash) -> Result<Option<Vec<u8>>, JournalStoreError> {
        self.checked_blob(&self.subjects(id), digest).await
    }

    async fn put_blob_at_epoch(
        &self,
        id: &JournalId,
        epoch: JournalEpoch,
        digest: &ContentHash,
        bytes: &[u8],
    ) -> Result<(), JournalStoreError> {
        let subjects = self.subjects(id);
        self.head_at(&subjects, epoch).await?;
        if ContentHash::of(bytes) != *digest {
            return Err(JournalStoreError::Invalid);
        }
        // Blobs sit outside the record wildcard, so a write that moves the
        // head never stores this blob: one look before the loop is enough.
        if self.checked_blob(&subjects, digest).await?.is_some() {
            return Ok(());
        }
        let payload = Bytes::copy_from_slice(bytes);
        self.guarded(&subjects, |head| {
            if head.cursor.epoch != epoch {
                return Err(JournalStoreError::Fenced);
            }
            Ok(Step::Write {
                subject: subjects.blob(digest),
                headers: HeaderMap::new(),
                payload: payload.clone(),
                then: (),
            })
        })
        .await?;
        Ok(())
    }

    async fn get_blob_at_epoch(
        &self,
        id: &JournalId,
        epoch: JournalEpoch,
        digest: &ContentHash,
    ) -> Result<Option<Vec<u8>>, JournalStoreError> {
        let subjects = self.subjects(id);
        let blob = self.checked_blob(&subjects, digest).await?;
        // Epochs only advance, so an epoch still current after the read was
        // current throughout it.
        self.head_at(&subjects, epoch).await?;
        Ok(blob)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rejected(err_code: u64) -> PublishError {
        let error: jetstream::Error = serde_json::from_value(serde_json::json!({
            "code": 400,
            "err_code": err_code,
            "description": "refused",
        }))
        .unwrap();
        PublishError::with_source(PublishErrorKind::Other, error)
    }

    fn classified(error: PublishError) -> Option<JournalStoreError> {
        match refusal(error) {
            Refused::Moved => None,
            Refused::Store(error) => Some(error),
        }
    }

    #[test]
    fn a_retired_incarnation_fences_its_writers() {
        assert_eq!(
            classified(rejected(ErrorCode::STREAM_NOT_MATCH.0)),
            Some(JournalStoreError::Fenced)
        );
        assert_eq!(
            classified(rejected(ErrorCode::STREAM_SEALED.0)),
            Some(JournalStoreError::Fenced)
        );
    }

    #[test]
    fn a_moved_head_is_read_again_and_anything_else_is_unavailable() {
        assert_eq!(classified(PublishError::new(PublishErrorKind::WrongLastSequence)), None);
        assert_eq!(
            classified(PublishError::new(PublishErrorKind::MaxPayloadExceeded)),
            Some(JournalStoreError::Invalid)
        );
        for kind in [
            PublishErrorKind::TimedOut,
            PublishErrorKind::BrokenPipe,
            PublishErrorKind::StreamNotFound,
        ] {
            assert_eq!(
                classified(PublishError::new(kind)),
                Some(JournalStoreError::Unavailable)
            );
        }
        assert_eq!(
            classified(rejected(ErrorCode::STREAM_STORE_FAILED.0)),
            Some(JournalStoreError::Unavailable)
        );
    }
}
