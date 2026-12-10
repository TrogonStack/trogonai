use async_nats::HeaderMap;
use async_nats::jetstream::consumer::pull;
use async_nats::jetstream::context;
use async_nats::jetstream::kv;
use async_nats::jetstream::message::{OutboundMessage, StreamMessage};
use async_nats::jetstream::publish::PublishAck;
use async_nats::jetstream::stream::{self, LastRawMessageError};
use async_nats::jetstream::{self};
use async_nats::subject::ToSubject;
use bytes::Bytes;
use futures::Stream;
use std::error::Error;
use std::future::{Future, IntoFuture};

/// A [`stream::Config`] field a service that provisions a stream is
/// authoritative for.
///
/// Everything absent from this enum belongs to whoever runs the cluster:
/// placement, storage tier, retention limits. Naming the owned fields as a
/// closed set, rather than handing reconciliation a merge closure, is what
/// makes the split hold -- there is no variant for `num_replicas`, so no
/// provisioning code can write one back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProvisionedStreamField {
    Subjects,
    DuplicateWindow,
    MaxAge,
    NoAck,
}

impl ProvisionedStreamField {
    fn reconcile(self, live: &mut stream::Config, declared: &stream::Config) {
        match self {
            Self::Subjects => live.subjects.clone_from(&declared.subjects),
            Self::DuplicateWindow => live.duplicate_window = declared.duplicate_window,
            Self::MaxAge => live.max_age = declared.max_age,
            Self::NoAck => live.no_ack = declared.no_ack,
        }
    }
}

/// The config a stream should hold once the `owned` fields of `declared` are
/// applied to `live`, leaving every other field as the server reports it.
#[must_use]
pub fn reconciled_stream_config(
    live: &stream::Config,
    declared: &stream::Config,
    owned: &[ProvisionedStreamField],
) -> stream::Config {
    let mut reconciled = live.clone();
    for field in owned {
        field.reconcile(&mut reconciled, declared);
    }
    reconciled
}

pub trait JetStreamContext: Send + Sync + Clone + 'static {
    type Error: Error + Send + Sync;
    type Stream: Send;

    fn get_or_create_stream<S: Into<stream::Config> + Send>(
        &self,
        config: S,
    ) -> impl Future<Output = Result<Self::Stream, Self::Error>> + Send;

    /// Create `desired` when the stream is absent; otherwise read the live
    /// config, apply the fields named by `owned`, and write the result back.
    ///
    /// Two behaviours are wrong here and this method is the narrow path
    /// between them. [`Self::get_or_create_stream`] returns an existing stream
    /// untouched, so a setting that carries a security property -- a
    /// `duplicate_window` sized to a signature timestamp tolerance, say --
    /// keeps whatever value it was first created with and the declared config
    /// never takes effect. Sending `desired` wholesale to `STREAM.UPDATE`
    /// instead reconciles the *entire* config, so every field the caller left
    /// at `Default::default()` overwrites what the operator set: replica
    /// count, storage tier, and retention limits all roll back on the next
    /// boot.
    ///
    /// [`ProvisionedStreamField`] is what separates the two, and it is a
    /// closed set precisely so a caller cannot widen its own authority.
    ///
    /// Implementations must write nothing when every named field already
    /// matches what the server reports. `STREAM.UPDATE` carries the whole
    /// config and accepts no expected-revision, so any write races an
    /// operator editing the same stream and one of the two changes is lost.
    /// JetStream offers no conditional form that would close that window, so
    /// not writing is what keeps it shut, and a boot against an
    /// already-reconciled stream is the case that actually happens.
    fn create_or_reconcile_stream<S: Into<stream::Config> + Send>(
        &self,
        desired: S,
        owned: &[ProvisionedStreamField],
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Reconcile only when the live stream still belongs to `subject_namespace`.
    ///
    /// The ownership check is performed immediately before an update. A false
    /// result means the stream was observed with subjects outside that
    /// namespace and no write was attempted. Implementations cannot make the
    /// read and `STREAM.UPDATE` atomic because JetStream exposes no expected
    /// revision for stream updates; callers must treat a true result as a
    /// mutation-time check, not a cross-process transaction.
    fn create_or_reconcile_stream_if_owned<S: Into<stream::Config> + Send>(
        &self,
        desired: S,
        owned: &[ProvisionedStreamField],
        subject_namespace: &str,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send;
}

pub trait JetStreamKeyValueStatus: Send + Sync + Clone + 'static {
    fn status(&self)
    -> impl Future<Output = Result<async_nats::jetstream::kv::bucket::Status, kv::StatusError>> + Send;
}

pub trait JetStreamKeyValueCreateWithTtl: Send + Sync + Clone + 'static {
    fn create_with_ttl(
        &self,
        key: &str,
        value: Bytes,
        ttl: std::time::Duration,
    ) -> impl Future<Output = Result<u64, kv::CreateError>> + Send;
}

pub trait JetStreamKeyValueUpdate: Send + Sync + Clone + 'static {
    fn update(
        &self,
        key: &str,
        value: Bytes,
        revision: u64,
    ) -> impl Future<Output = Result<u64, kv::UpdateError>> + Send;
}

pub trait JetStreamKeyValueDeleteExpectRevision: Send + Sync + Clone + 'static {
    fn delete_expect_revision(
        &self,
        key: &str,
        revision: Option<u64>,
    ) -> impl Future<Output = Result<(), kv::DeleteError>> + Send;
}

pub trait JetStreamCreateKeyValue: Send + Sync + Clone + 'static {
    type Store: JetStreamKeyValueStatus
        + JetStreamKeyValueCreateWithTtl
        + JetStreamKeyValueUpdate
        + JetStreamKeyValueDeleteExpectRevision
        + Clone
        + Send
        + Sync
        + 'static;

    fn create_key_value(
        &self,
        config: kv::Config,
    ) -> impl Future<Output = Result<Self::Store, context::CreateKeyValueError>> + Send;
}

pub trait JetStreamGetKeyValue: Send + Sync + Clone + 'static {
    type Store: JetStreamKeyValueStatus
        + JetStreamKeyValueCreateWithTtl
        + JetStreamKeyValueUpdate
        + JetStreamKeyValueDeleteExpectRevision
        + Clone
        + Send
        + Sync
        + 'static;

    fn get_key_value<T: Into<String> + Send>(
        &self,
        bucket: T,
    ) -> impl Future<Output = Result<Self::Store, context::KeyValueError>> + Send;
}

pub trait JetStreamPublisher: Send + Sync + Clone + 'static {
    type PublishError: Error + Send + Sync;
    type AckFuture: IntoFuture<Output = Result<PublishAck, Self::PublishError>, IntoFuture: Send> + Send;

    fn publish_with_headers<S: ToSubject + Send>(
        &self,
        subject: S,
        headers: HeaderMap,
        payload: Bytes,
    ) -> impl Future<Output = Result<Self::AckFuture, Self::PublishError>> + Send;
}

pub trait JetStreamPublishMessage: Send + Sync + Clone + 'static {
    type PublishError: Error + Send + Sync;
    type AckFuture: IntoFuture<Output = Result<PublishAck, Self::PublishError>, IntoFuture: Send> + Send;

    fn publish_message(
        &self,
        message: OutboundMessage,
    ) -> impl Future<Output = Result<Self::AckFuture, Self::PublishError>> + Send;
}

pub trait JetStreamGetStream: Send + Sync + Clone + 'static {
    type Error: Error + Send + Sync;
    type Stream: JetStreamCreateConsumer + JetStreamDeleteConsumer + Send;

    fn get_stream<T: AsRef<str> + Send>(
        &self,
        stream_name: T,
    ) -> impl Future<Output = Result<Self::Stream, Self::Error>> + Send;
}

pub trait JetStreamLastRawMessageBySubject: Send + 'static {
    fn get_last_raw_message_by_subject(
        &self,
        subject: &str,
    ) -> impl Future<Output = Result<StreamMessage, LastRawMessageError>> + Send;
}

/// Reads, from the stream leader, the first message on `subject` at or after
/// `sequence`.
pub trait JetStreamFirstRawMessageBySubject: Send + Sync + 'static {
    fn get_first_raw_message_by_subject(
        &self,
        subject: &str,
        sequence: u64,
    ) -> impl Future<Output = Result<StreamMessage, stream::RawMessageError>> + Send;
}

pub trait JetStreamGetStreamInfo: Send + Sync + Clone + 'static {
    fn get_info(&self) -> impl Future<Output = Result<stream::Info, stream::InfoError>> + Send;
}

/// The info a stream handle was opened with, read without a request.
pub trait JetStreamCachedInfo: Send + Sync + Clone + 'static {
    fn cached_info(&self) -> stream::Info;
}

/// Which messages a stream no longer holds: everything below `first_sequence`,
/// and the sequences in `deleted` above it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeletedSequences {
    pub first_sequence: u64,
    pub deleted: Vec<u64>,
}

/// Reads [`DeletedSequences`] in one request (stream info with deleted details).
pub trait JetStreamDeletedSequences: Send + Sync + Clone + 'static {
    fn deleted_sequences(&self) -> impl Future<Output = Result<DeletedSequences, stream::InfoError>> + Send;
}

pub trait JetStreamGetRawMessage: Send + Sync + Clone + 'static {
    fn get_raw_message(
        &self,
        sequence: u64,
    ) -> impl Future<Output = Result<StreamMessage, stream::RawMessageError>> + Send;
}

pub trait JetStreamKvGet: Send + Sync + Clone + 'static {
    fn get(&self, key: String) -> impl Future<Output = Result<Option<Bytes>, kv::EntryError>> + Send;
}

pub trait JetStreamKvEntry: Send + Sync + Clone + 'static {
    fn entry(&self, key: String) -> impl Future<Output = Result<Option<kv::Entry>, kv::EntryError>> + Send;
}

pub trait JetStreamKvCreate: Send + Sync + Clone + 'static {
    fn create(&self, key: &str, value: Bytes) -> impl Future<Output = Result<u64, kv::CreateError>> + Send;
}

pub trait JetStreamKvKeys: Send + Sync + Clone + 'static {
    type Keys: Stream<Item = Result<String, kv::WatcherError>> + Unpin + Send + 'static;

    fn keys(&self) -> impl Future<Output = Result<Self::Keys, kv::HistoryError>> + Send;
}

pub trait JetStreamCreateConsumer: Send + 'static {
    type Error: Error + Send + Sync;
    type Consumer: JetStreamConsumer;

    fn create_consumer(&self, config: pull::Config)
    -> impl Future<Output = Result<Self::Consumer, Self::Error>> + Send;
}

pub trait JetStreamDeleteConsumer: Send + Sync + 'static {
    type Error: Error + Send + Sync;
    type Response: Send;

    fn delete_consumer(&self, name: &str) -> impl Future<Output = Result<Self::Response, Self::Error>> + Send;
}

pub trait JetStreamConsumer: Send + Sync + 'static {
    /// Error from the `messages()` call itself. Maps to async_nats `StreamError`.
    type StreamError: Error + Send + Sync;
    /// Error yielded by individual stream items. Maps to async_nats `MessagesError`.
    type MessagesError: Error + Send + Sync;
    type Message: Send + 'static;
    type Messages: Stream<Item = Result<Self::Message, Self::MessagesError>> + Unpin + Send + 'static;

    fn messages(&self) -> impl Future<Output = Result<Self::Messages, Self::StreamError>> + Send;
}

/// The message type produced by the consumer at the end of the
/// `J → Stream → Consumer → Message` chain.
pub type JsMessageOf<J> =
    <<<J as JetStreamGetStream>::Stream as JetStreamCreateConsumer>::Consumer as JetStreamConsumer>::Message;

impl JetStreamKeyValueStatus for jetstream::kv::Store {
    fn status(
        &self,
    ) -> impl Future<Output = Result<async_nats::jetstream::kv::bucket::Status, kv::StatusError>> + Send {
        jetstream::kv::Store::status(self)
    }
}

impl JetStreamKeyValueCreateWithTtl for jetstream::kv::Store {
    async fn create_with_ttl(&self, key: &str, value: Bytes, ttl: std::time::Duration) -> Result<u64, kv::CreateError> {
        self.create_with_ttl(key, value, ttl).await
    }
}

impl JetStreamKeyValueUpdate for jetstream::kv::Store {
    async fn update(&self, key: &str, value: Bytes, revision: u64) -> Result<u64, kv::UpdateError> {
        self.update(key, value, revision).await
    }
}

impl JetStreamKeyValueDeleteExpectRevision for jetstream::kv::Store {
    async fn delete_expect_revision(&self, key: &str, revision: Option<u64>) -> Result<(), kv::DeleteError> {
        self.delete_expect_revision(key, revision).await
    }
}

impl JetStreamCreateKeyValue for jetstream::Context {
    type Store = kv::Store;

    fn create_key_value(
        &self,
        config: kv::Config,
    ) -> impl Future<Output = Result<Self::Store, context::CreateKeyValueError>> + Send {
        jetstream::Context::create_key_value(self, config)
    }
}

impl JetStreamGetKeyValue for jetstream::Context {
    type Store = kv::Store;

    fn get_key_value<T: Into<String> + Send>(
        &self,
        bucket: T,
    ) -> impl Future<Output = Result<Self::Store, context::KeyValueError>> + Send {
        jetstream::Context::get_key_value(self, bucket)
    }
}

impl JetStreamPublisher for jetstream::Context {
    type PublishError = context::PublishError;
    type AckFuture = context::PublishAckFuture;

    fn publish_with_headers<S: ToSubject + Send>(
        &self,
        subject: S,
        headers: HeaderMap,
        payload: Bytes,
    ) -> impl Future<Output = Result<Self::AckFuture, Self::PublishError>> + Send {
        jetstream::Context::publish_with_headers(self, subject, headers, payload)
    }
}

impl JetStreamPublishMessage for jetstream::Context {
    type PublishError = context::PublishError;
    type AckFuture = context::PublishAckFuture;

    fn publish_message(
        &self,
        message: OutboundMessage,
    ) -> impl Future<Output = Result<Self::AckFuture, Self::PublishError>> + Send {
        context::traits::Publisher::publish_message(self, message)
    }
}

impl JetStreamGetStream for jetstream::Context {
    type Error = context::GetStreamError;
    type Stream = stream::Stream;

    fn get_stream<T: AsRef<str> + Send>(
        &self,
        stream_name: T,
    ) -> impl Future<Output = Result<Self::Stream, Self::Error>> + Send {
        jetstream::Context::get_stream(self, stream_name)
    }
}

impl JetStreamCreateConsumer for jetstream::stream::Stream {
    type Error = async_nats::jetstream::stream::ConsumerError;
    type Consumer = jetstream::consumer::Consumer<pull::Config>;

    async fn create_consumer(&self, config: pull::Config) -> Result<Self::Consumer, Self::Error> {
        self.create_consumer(config).await
    }
}

impl<I: Send + Sync + 'static> JetStreamDeleteConsumer for jetstream::stream::Stream<I> {
    type Error = stream::ConsumerError;
    type Response = stream::DeleteStatus;

    async fn delete_consumer(&self, name: &str) -> Result<Self::Response, Self::Error> {
        jetstream::stream::Stream::delete_consumer(self, name).await
    }
}

impl JetStreamLastRawMessageBySubject for jetstream::stream::Stream {
    async fn get_last_raw_message_by_subject(&self, subject: &str) -> Result<StreamMessage, LastRawMessageError> {
        jetstream::stream::Stream::get_last_raw_message_by_subject(self, subject).await
    }
}

impl JetStreamFirstRawMessageBySubject for jetstream::stream::Stream {
    async fn get_first_raw_message_by_subject(
        &self,
        subject: &str,
        sequence: u64,
    ) -> Result<StreamMessage, stream::RawMessageError> {
        jetstream::stream::Stream::get_first_raw_message_by_subject(self, subject, sequence).await
    }
}

impl JetStreamSubjectPurger for jetstream::stream::Stream {
    type PurgeResponse = stream::PurgeResponse;
    type Error = stream::PurgeError;

    async fn purge_subject_messages(&self, subject: &str) -> Result<Self::PurgeResponse, Self::Error> {
        self.purge().filter(subject).await
    }
}

impl JetStreamGetStreamInfo for jetstream::stream::Stream {
    async fn get_info(&self) -> Result<stream::Info, stream::InfoError> {
        jetstream::stream::Stream::get_info(self).await
    }
}

impl JetStreamCachedInfo for jetstream::stream::Stream {
    fn cached_info(&self) -> stream::Info {
        jetstream::stream::Stream::cached_info(self).clone()
    }
}

impl JetStreamDeletedSequences for jetstream::stream::Stream {
    async fn deleted_sequences(&self) -> Result<DeletedSequences, stream::InfoError> {
        let state = self.info_builder().with_deleted(true).fetch().await?.info.state;
        Ok(DeletedSequences {
            first_sequence: state.first_sequence,
            deleted: state.deleted.unwrap_or_default(),
        })
    }
}

impl JetStreamGetRawMessage for jetstream::stream::Stream {
    async fn get_raw_message(&self, sequence: u64) -> Result<StreamMessage, stream::RawMessageError> {
        jetstream::stream::Stream::get_raw_message(self, sequence).await
    }
}

impl JetStreamKvGet for kv::Store {
    async fn get(&self, key: String) -> Result<Option<Bytes>, kv::EntryError> {
        kv::Store::get(self, key).await
    }
}

impl JetStreamKvEntry for kv::Store {
    async fn entry(&self, key: String) -> Result<Option<kv::Entry>, kv::EntryError> {
        kv::Store::entry(self, key).await
    }
}

impl JetStreamKvCreate for kv::Store {
    async fn create(&self, key: &str, value: Bytes) -> Result<u64, kv::CreateError> {
        kv::Store::create(self, key, value).await
    }
}

impl JetStreamKvKeys for kv::Store {
    type Keys = kv::Keys;

    async fn keys(&self) -> Result<Self::Keys, kv::HistoryError> {
        kv::Store::keys(self).await
    }
}

impl JetStreamConsumer for jetstream::consumer::Consumer<pull::Config> {
    type StreamError = async_nats::jetstream::consumer::StreamError;
    type MessagesError = async_nats::jetstream::consumer::pull::MessagesError;
    type Message = jetstream::Message;
    type Messages = async_nats::jetstream::consumer::pull::Stream;

    async fn messages(&self) -> Result<Self::Messages, Self::StreamError> {
        self.messages().await
    }
}

pub trait JetStreamSubjectPurger: Send + Sync + Clone + 'static {
    type PurgeResponse: PurgeOutcome + Send;
    type Error: Error + Send + Sync;

    fn purge_subject_messages(
        &self,
        subject: &str,
    ) -> impl Future<Output = Result<Self::PurgeResponse, Self::Error>> + Send;
}

/// Whether the server acknowledged a purge as successful.
///
/// A JetStream purge can complete without a transport error while still
/// reporting `success: false`; callers must treat that as a failed purge.
pub trait PurgeOutcome {
    fn is_success(&self) -> bool;
}

impl PurgeOutcome for () {
    fn is_success(&self) -> bool {
        true
    }
}

impl PurgeOutcome for stream::PurgeResponse {
    fn is_success(&self) -> bool {
        self.success
    }
}

#[cfg(test)]
mod tests;
