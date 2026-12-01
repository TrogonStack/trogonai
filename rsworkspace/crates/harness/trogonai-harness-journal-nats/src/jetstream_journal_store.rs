use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use async_nats::HeaderMap;
use async_nats::header::{NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, NATS_EXPECTED_STREAM};
use async_nats::jetstream::consumer::{DeliverPolicy, pull};
use async_nats::jetstream::context::{PublishError, PublishErrorKind};
use async_nats::jetstream::stream::{LastRawMessageErrorKind, Stream};
use async_nats::jetstream::{self, Context, ErrorCode};
use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt;
use tokio::runtime::Handle;
use trogonai_harness_host::Clock;
use trogonai_harness_host::journal::{
    JournalCursor, JournalEpoch, JournalId, JournalLoad, JournalStore, JournalStoreError, LoadBounds,
};
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::hex;

use crate::JournalStreamConfig;
use crate::constants::{
    AUTHORITY_TOKEN, BLOB_TOKEN, EVENT_TOKEN, EXPECTED_LAST_SUBJECT_SEQUENCE_SUBJECT, MAX_ATTEMPTS,
    MAX_CACHED_AUTHORITIES, RECORD_OVERHEAD_BYTES, SEQUENCE_HEADER, SNAPSHOT_TOKEN, TAIL_READ_TIMEOUT,
};
use crate::record::{self, Head, Retry};
use trogonai_harness_host::authority::Authority;

mod handoff;

/// A [`JournalStore`] and [`HandoffStore`](trogonai_harness_host::handoff::HandoffStore)
/// on one JetStream stream incarnation.
///
/// Every operation runs on the Tokio runtime the store was opened on, so
/// callers may drive it from any executor, and the synchronous authority
/// checks wait for it with a bounded timeout instead of blocking the runtime.
#[derive(Clone)]
pub struct JetStreamJournalStore {
    inner: Arc<Inner>,
    runtime: Handle,
}

impl std::fmt::Debug for JetStreamJournalStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("JetStreamJournalStore")
            .field("config", &self.inner.config)
            .finish_non_exhaustive()
    }
}

struct Inner {
    context: Context,
    stream: Stream,
    config: JournalStreamConfig,
    max_record_bytes: usize,
    clock: Arc<dyn Clock>,
    /// The last authority read per journal, by its stream sequence. A record
    /// at a sequence never changes, so a cached one is never stale; the head
    /// still comes from a fresh read and only names which record is current.
    authorities: Mutex<HashMap<String, (u64, Arc<Authority>)>>,
}

/// A spawned operation that is aborted when its caller stops waiting for it.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The subjects of one journal.
struct Subjects {
    base: String,
    records: String,
    event: String,
    snapshot: String,
    authority: String,
}

impl Subjects {
    fn new(base: String) -> Self {
        Self {
            records: format!("{base}.*"),
            event: format!("{base}.{EVENT_TOKEN}"),
            snapshot: format!("{base}.{SNAPSHOT_TOKEN}"),
            authority: format!("{base}.{AUTHORITY_TOKEN}"),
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

/// What a guarded write does with the state it read.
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

impl<T> Step<T> {
    fn map<U>(self, f: impl FnOnce(T) -> U) -> Step<U> {
        match self {
            Self::Done(value) => Step::Done(f(value)),
            Self::Write {
                subject,
                headers,
                payload,
                then,
            } => Step::Write {
                subject,
                headers,
                payload,
                then: f(then),
            },
        }
    }
}

/// What a guarded write needs read alongside the head.
#[derive(Clone, Copy)]
struct Needs {
    authority: bool,
    prefix: Option<LoadBounds>,
}

impl Needs {
    const HEAD: Self = Self {
        authority: false,
        prefix: None,
    };
    const AUTHORITY: Self = Self {
        authority: true,
        prefix: None,
    };
}

/// One consistent read of a journal: its head, and what the write needs.
struct View {
    head: Head,
    authority: Arc<Authority>,
    prefix: Option<JournalLoad>,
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
    /// Claims are checked against `clock`, and every operation runs on the
    /// current Tokio runtime.
    pub async fn open(
        context: Context,
        config: JournalStreamConfig,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, JournalStoreError> {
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
            inner: Arc::new(Inner {
                context,
                stream,
                config,
                max_record_bytes,
                clock,
                authorities: Mutex::default(),
            }),
            runtime: Handle::current(),
        })
    }

    /// Creates the stream if it is missing, then opens the store on it.
    pub async fn create(
        context: Context,
        config: JournalStreamConfig,
        replicas: usize,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, JournalStoreError> {
        context
            .get_or_create_stream(config.stream_config(replicas))
            .await
            .map_err(|_| JournalStoreError::Unavailable)?;
        Self::open(context, config, clock).await
    }

    /// Runs `operation` on the store's runtime and awaits it from any executor.
    /// Dropping the returned future aborts the operation, as dropping a local
    /// store's future would, so an abandoned wait does not outlive its caller.
    fn run<T, E, F, O>(&self, operation: O) -> impl Future<Output = Result<T, E>> + use<T, E, F, O>
    where
        O: FnOnce(Arc<Inner>) -> F,
        T: Send + 'static,
        E: From<JournalStoreError> + Send + 'static,
        F: Future<Output = Result<T, E>> + Send + 'static,
    {
        let mut task = AbortOnDrop(self.runtime.spawn(operation(self.inner.clone())));
        async move {
            (&mut task.0)
                .await
                .unwrap_or_else(|_| Err(JournalStoreError::Unavailable.into()))
        }
    }
}

impl Inner {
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
            Some(stored) => {
                let head = Head::from_record(stored.sequence, stored.subject == subjects.authority, &stored.headers)?;
                Ok((head, Some(stored)))
            }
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

    /// The authority the head names, or `None` if a checkpoint purged it
    /// after the head was read.
    async fn authority(
        &self,
        subjects: &Subjects,
        head: &Head,
        last: Option<&Stored>,
    ) -> Result<Option<Arc<Authority>>, JournalStoreError> {
        let Some(sequence) = head.authority else {
            return Ok(Some(Arc::default()));
        };
        if let Some((cached, authority)) = self.cache().get(&subjects.base)
            && *cached == sequence
        {
            return Ok(Some(Arc::clone(authority)));
        }
        let payload = match last {
            Some(stored) if stored.sequence == sequence => stored.payload.clone(),
            _ => match self.stream.get_raw_message(sequence).await {
                Ok(message) => message.payload,
                Err(error) if error.kind() == LastRawMessageErrorKind::NoMessageFound => return Ok(None),
                Err(_) => return Err(JournalStoreError::Unavailable),
            },
        };
        // A stored record never changes, so one that does not decode never
        // will: refuse it, rather than answer an error callers retry.
        let authority: Arc<Authority> =
            Arc::new(serde_json::from_slice(&payload).map_err(|_| JournalStoreError::Invalid)?);
        let mut cache = self.cache();
        if cache.len() >= MAX_CACHED_AUTHORITIES {
            cache.clear();
        }
        cache.insert(subjects.base.clone(), (sequence, Arc::clone(&authority)));
        Ok(Some(authority))
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, HashMap<String, (u64, Arc<Authority>)>> {
        self.authorities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// One consistent read of what `needs` asks for, or `None` if the journal
    /// moved while it was being read.
    async fn view(&self, subjects: &Subjects, needs: Needs) -> Result<Option<View>, JournalStoreError> {
        let (head, last) = self.head_record(subjects).await?;
        let authority = if needs.authority {
            match self.authority(subjects, &head, last.as_ref()).await? {
                Some(authority) => authority,
                None => return Ok(None),
            }
        } else {
            Arc::default()
        };
        let prefix = match needs.prefix {
            Some(bounds) => match self.load_at(subjects, &head, last, bounds).await? {
                Some(load) => Some(load),
                None => return Ok(None),
            },
            None => None,
        };
        Ok(Some(View {
            head,
            authority,
            prefix,
        }))
    }

    /// Reads the journal, lets `plan` decide on it, and publishes what it
    /// asks for guarded on that head, reading again whenever another record
    /// lands first. Answers the plan's value and, for a write, its sequence.
    async fn guarded<T, E: From<JournalStoreError>>(
        &self,
        subjects: &Subjects,
        needs: Needs,
        mut plan: impl FnMut(&View) -> Result<Step<T>, E>,
    ) -> Result<(T, Option<u64>), E> {
        for _ in 0..MAX_ATTEMPTS {
            let Some(view) = self.view(subjects, needs).await? else {
                continue;
            };
            let (subject, headers, payload, then) = match plan(&view)? {
                Step::Done(value) => return Ok((value, None)),
                Step::Write {
                    subject,
                    headers,
                    payload,
                    then,
                } => (subject, headers, payload, then),
            };
            match self
                .publish(subjects, subject, headers, Guard::Records(view.head.guard), payload)
                .await
            {
                Ok(sequence) => return Ok((then, Some(sequence))),
                Err(Refused::Moved) => {}
                Err(Refused::Store(error)) => return Err(error.into()),
            }
        }
        Err(JournalStoreError::Unavailable.into())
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

    /// The complete snapshot and tail ending at `head`, or `None` if a
    /// checkpoint moved them while they were being read.
    async fn load_at(
        &self,
        subjects: &Subjects,
        head: &Head,
        last: Option<Stored>,
        bounds: LoadBounds,
    ) -> Result<Option<JournalLoad>, JournalStoreError> {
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
            match self.tail(subjects, after, covered + 1, count, budget).await {
                Ok(Some(events)) => events,
                Ok(None) => return Ok(None),
                Err(JournalStoreError::TooLarge) => return Err(JournalStoreError::TooLarge),
                // A checkpoint purging the tail mid-read can surface as a
                // stalled or failed read; only a newer snapshot makes it a retry.
                Err(error) => {
                    let latest = self.last(&subjects.snapshot).await?.map_or(0, |stored| stored.sequence);
                    return if latest == after { Err(error) } else { Ok(None) };
                }
            }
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

    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        let subjects = self.subjects(id);
        for _ in 0..MAX_ATTEMPTS {
            let (head, last) = self.head_record(&subjects).await?;
            if let Some(load) = self.load_at(&subjects, &head, last, bounds).await? {
                return Ok(load);
            }
        }
        Err(JournalStoreError::Unavailable)
    }

    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        event: Bytes,
    ) -> Result<JournalCursor, JournalStoreError> {
        let subjects = self.subjects(id);
        let digest = ContentHash::of(&event);
        let (receipt, _) = self
            .guarded(&subjects, Needs::HEAD, |view| {
                append_step(&subjects, &view.head, expected, digest, &event)
            })
            .await?;
        Ok(receipt)
    }

    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: Bytes,
    ) -> Result<(), JournalStoreError> {
        let subjects = self.subjects(id);
        let ((), sequence) = self
            .guarded(&subjects, Needs::HEAD, |view| {
                checkpoint_step(&subjects, &view.head, expected, &snapshot)
            })
            .await?;
        self.compact(&subjects, sequence).await;
        Ok(())
    }

    /// Purges the records a durable snapshot at `sequence` replaced, keeping
    /// the latest authority record. A failed purge only leaves records no
    /// load reads.
    async fn compact(&self, subjects: &Subjects, sequence: Option<u64>) {
        let Some(sequence) = sequence else {
            return;
        };
        let purge = |filter: &str, keep: Option<u64>| {
            let purge = self.stream.purge().filter(filter);
            async move {
                let purged = match keep {
                    Some(keep) => purge.keep(keep).await,
                    None => purge.sequence(sequence).await,
                };
                if let Err(error) = purged {
                    tracing::warn!(%error, "journal purge failed after checkpoint");
                }
            }
        };
        futures_util::join!(
            purge(&subjects.event, None),
            purge(&subjects.snapshot, None),
            purge(&subjects.authority, Some(1)),
        );
    }

    async fn put_blob(&self, id: &JournalId, digest: ContentHash, bytes: Bytes) -> Result<(), JournalStoreError> {
        if ContentHash::of(&bytes) != digest {
            return Err(JournalStoreError::Invalid);
        }
        let subjects = self.subjects(id);
        match self
            .publish(
                &subjects,
                subjects.blob(&digest),
                HeaderMap::new(),
                Guard::Absent,
                bytes,
            )
            .await
        {
            // Content addressing makes a blob already stored the same blob.
            Ok(_) | Err(Refused::Moved) => Ok(()),
            Err(Refused::Store(error)) => Err(error),
        }
    }

    async fn put_blob_at_epoch(
        &self,
        id: &JournalId,
        epoch: JournalEpoch,
        digest: ContentHash,
        bytes: Bytes,
    ) -> Result<(), JournalStoreError> {
        if ContentHash::of(&bytes) != digest {
            return Err(JournalStoreError::Invalid);
        }
        let subjects = self.subjects(id);
        // Blobs sit outside the record wildcard, so a write that moves the
        // head never stores this blob: one look before the loop is enough.
        // A blob already stored still needs the epoch, read after the look:
        // epochs only advance, so one current then was current throughout.
        if self.checked_blob(&subjects, &digest).await?.is_some() {
            self.head_at(&subjects, epoch).await?;
            return Ok(());
        }
        self.guarded(&subjects, Needs::HEAD, |view| {
            if view.head.cursor.epoch != epoch {
                return Err(JournalStoreError::Fenced);
            }
            Ok(Step::Write {
                subject: subjects.blob(&digest),
                headers: HeaderMap::new(),
                payload: bytes.clone(),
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
        digest: ContentHash,
    ) -> Result<Option<Vec<u8>>, JournalStoreError> {
        let subjects = self.subjects(id);
        let blob = self.checked_blob(&subjects, &digest).await?;
        // Epochs only advance, so an epoch still current after the read was
        // current throughout it.
        self.head_at(&subjects, epoch).await?;
        Ok(blob)
    }
}

/// The append of `event` at `expected` on top of `head`.
fn append_step(
    subjects: &Subjects,
    head: &Head,
    expected: JournalCursor,
    digest: ContentHash,
    event: &Bytes,
) -> Result<Step<JournalCursor>, JournalStoreError> {
    let receipt = expected.successor()?;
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
        headers: record::headers(receipt, Some(Retry { expected, digest }), head.authority),
        payload: event.clone(),
        then: receipt,
    })
}

/// The checkpoint of `snapshot` at `expected` on top of `head`.
fn checkpoint_step(
    subjects: &Subjects,
    head: &Head,
    expected: JournalCursor,
    snapshot: &Bytes,
) -> Result<Step<()>, JournalStoreError> {
    if head.cursor != expected {
        return Err(JournalStoreError::Fenced);
    }
    Ok(Step::Write {
        subject: subjects.snapshot.clone(),
        headers: record::headers(expected, head.retry, head.authority),
        payload: snapshot.clone(),
        then: (),
    })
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
        let id = id.clone();
        self.run(move |inner| async move { inner.load(&id, bounds).await })
            .await
    }

    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        let (id, event) = (id.clone(), Bytes::copy_from_slice(event));
        self.run(move |inner| async move { inner.append(&id, expected, event).await })
            .await
    }

    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        let (id, snapshot) = (id.clone(), Bytes::copy_from_slice(snapshot));
        self.run(move |inner| async move { inner.checkpoint(&id, expected, snapshot).await })
            .await
    }

    fn max_record_bytes(&self) -> usize {
        self.inner.max_record_bytes
    }

    async fn put_blob(&self, id: &JournalId, digest: &ContentHash, bytes: &[u8]) -> Result<(), JournalStoreError> {
        let (id, digest, bytes) = (id.clone(), *digest, Bytes::copy_from_slice(bytes));
        self.run(move |inner| async move { inner.put_blob(&id, digest, bytes).await })
            .await
    }

    async fn get_blob(&self, id: &JournalId, digest: &ContentHash) -> Result<Option<Vec<u8>>, JournalStoreError> {
        let (id, digest) = (id.clone(), *digest);
        self.run(move |inner| async move { inner.checked_blob(&inner.subjects(&id), &digest).await })
            .await
    }

    async fn put_blob_at_epoch(
        &self,
        id: &JournalId,
        epoch: JournalEpoch,
        digest: &ContentHash,
        bytes: &[u8],
    ) -> Result<(), JournalStoreError> {
        let (id, digest, bytes) = (id.clone(), *digest, Bytes::copy_from_slice(bytes));
        self.run(move |inner| async move { inner.put_blob_at_epoch(&id, epoch, digest, bytes).await })
            .await
    }

    async fn get_blob_at_epoch(
        &self,
        id: &JournalId,
        epoch: JournalEpoch,
        digest: &ContentHash,
    ) -> Result<Option<Vec<u8>>, JournalStoreError> {
        let (id, digest) = (id.clone(), *digest);
        self.run(move |inner| async move { inner.get_blob_at_epoch(&id, epoch, digest).await })
            .await
    }
}

#[cfg(test)]
mod tests;
