use std::future::Future;
use std::time::Duration;

use async_nats::jetstream::stream::{
    Config as StreamConfig, DiscardPolicy, PersistenceMode, RetentionPolicy, StorageType,
};
use async_nats::jetstream::{self, kv};
use trogon_decider_nats::{
    EnsureBucketError, EnsureStreamError, JetStreamStore, ProtectedHistoryError, StreamStoreError, StreamSubject,
    StreamSubjectResolver, SubjectScope, SubjectScopeError, SubjectState, ensure_bucket, ensure_stream,
    require_protected_history, subject_current_position,
};
use trogon_decider_runtime::{
    CommandExecution, EventDecode, EventDecodeOutcome, Evolve, ReadFrom, ReadStreamRequest, StreamAppend,
    StreamPosition, StreamRead,
};

use super::commands::{ClaimInvocation, FenceOwner, RecordAcceptance, RecordSendIntent, RecordTerminal};
use super::event::RelayInvocationEvent;
use super::key::RelayInvocationKey;
use super::restore::{RestoreFence, RestoreFenceError};
use super::state::{RelayInvocationState, RelayPhase};

#[derive(Debug, thiserror::Error)]
pub enum RelayJournalError {
    #[error("journal command failed")]
    Command(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("journal read failed")]
    Read(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("journal event decode failed")]
    Decode(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("journal event is invalid")]
    Evolve(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("restore fence is unavailable")]
    RestoreFence(#[source] RestoreFenceError),
    #[error("journal state belongs to restore epoch {state_epoch}, current epoch is {current_epoch}")]
    RestoreEpochMismatch { state_epoch: u64, current_epoch: u64 },
}

#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    #[error("journal subject scope is invalid")]
    Scope(#[from] SubjectScopeError),
    #[error("journal subject is invalid")]
    Subject(#[from] async_nats::SubjectError),
    #[error("journal stream position could not be read")]
    Position(#[from] StreamStoreError),
    #[error("journal stream could not be provisioned")]
    Stream(#[from] EnsureStreamError),
    #[error("journal snapshot bucket could not be provisioned")]
    Bucket(#[from] EnsureBucketError),
    #[error("journal stream is not protected history")]
    ProtectedHistory(#[from] ProtectedHistoryError),
    #[error("restore fence is unavailable")]
    RestoreFence(#[from] RestoreFenceError),
}

/// The stream shape required for authoritative relay history.
pub fn protected_relay_stream_config(
    name: impl Into<String>,
    subject_prefix: impl Into<String>,
) -> Result<StreamConfig, JournalError> {
    let config = StreamConfig {
        name: name.into(),
        subjects: vec![format!("{}.>", subject_prefix.into())],
        storage: StorageType::File,
        persist_mode: Some(PersistenceMode::Default),
        retention: RetentionPolicy::Limits,
        discard: DiscardPolicy::New,
        max_age: Duration::ZERO,
        deny_delete: true,
        deny_purge: true,
        allow_rollup: false,
        allow_atomic_publish: true,
        no_ack: false,
        sealed: false,
        allow_message_ttl: false,
        allow_message_counter: false,
        ..Default::default()
    };
    require_protected_history(&config)?;
    Ok(config)
}

pub trait RelayJournal: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    fn claim(&self, command: ClaimInvocation) -> impl Future<Output = Result<(), Self::Error>> + Send;

    fn fence_owner(&self, command: FenceOwner) -> impl Future<Output = Result<(), Self::Error>> + Send;

    fn record_acceptance(&self, command: RecordAcceptance) -> impl Future<Output = Result<(), Self::Error>> + Send;

    fn record_send_intent(
        &self,
        command: RecordSendIntent,
    ) -> impl Future<Output = Result<StreamPosition, Self::Error>> + Send;

    fn record_terminal(&self, command: RecordTerminal) -> impl Future<Output = Result<(), Self::Error>> + Send;

    fn load(&self, key: &RelayInvocationKey) -> impl Future<Output = Result<RelayInvocationState, Self::Error>> + Send;
}

#[derive(Clone, Debug)]
pub struct DeciderJournal<S> {
    store: S,
    restore_fence: Option<RestoreFence>,
}

impl<S> DeciderJournal<S> {
    pub const fn new(store: S) -> Self {
        Self {
            store,
            restore_fence: None,
        }
    }

    pub const fn with_restore_fence(store: S, restore_fence: RestoreFence) -> Self {
        Self {
            store,
            restore_fence: Some(restore_fence),
        }
    }

    pub const fn store(&self) -> &S {
        &self.store
    }

    pub const fn restore_fence(&self) -> Option<&RestoreFence> {
        self.restore_fence.as_ref()
    }

    async fn apply_restore_epoch(&self, command_epoch: &mut u64) -> Result<(), RelayJournalError> {
        if let Some(fence) = &self.restore_fence {
            *command_epoch = fence.current().await.map_err(RelayJournalError::RestoreFence)?;
        }
        Ok(())
    }
}

impl<S> DeciderJournal<S>
where
    S: StreamRead<str> + StreamAppend<str> + Sync,
{
    async fn execute<C>(&self, command: &C) -> Result<StreamPosition, RelayJournalError>
    where
        C: trogon_decider_runtime::Decider<StreamId = str> + Sync,
        C::State: Send,
        C::DecideError: Send + Sync + 'static,
        <C::State as Evolve<C::Event>>::Error: Send + Sync + 'static,
        C::Event: Clone
            + trogon_decider_runtime::EventEncode
            + EventDecode
            + trogon_decider_runtime::EventType
            + trogon_decider_runtime::EventIdentity,
    {
        CommandExecution::new(&self.store, command)
            .execute()
            .await
            .map(|result| result.stream_position)
            .map_err(|error| RelayJournalError::Command(Box::new(error)))
    }
}

impl<S> RelayJournal for DeciderJournal<S>
where
    S: StreamRead<str> + StreamAppend<str> + Sync + Send,
{
    type Error = RelayJournalError;

    async fn claim(&self, mut command: ClaimInvocation) -> Result<(), Self::Error> {
        self.apply_restore_epoch(&mut command.restore_epoch).await?;
        self.execute(&command).await.map(|_| ())
    }

    async fn fence_owner(&self, mut command: FenceOwner) -> Result<(), Self::Error> {
        self.apply_restore_epoch(&mut command.restore_epoch).await?;
        self.execute(&command).await.map(|_| ())
    }

    async fn record_acceptance(&self, mut command: RecordAcceptance) -> Result<(), Self::Error> {
        self.apply_restore_epoch(&mut command.restore_epoch).await?;
        self.execute(&command).await.map(|_| ())
    }

    async fn record_send_intent(&self, mut command: RecordSendIntent) -> Result<StreamPosition, Self::Error> {
        self.apply_restore_epoch(&mut command.restore_epoch).await?;
        self.execute(&command).await
    }

    async fn record_terminal(&self, mut command: RecordTerminal) -> Result<(), Self::Error> {
        self.apply_restore_epoch(&mut command.restore_epoch).await?;
        self.execute(&command).await.map(|_| ())
    }

    async fn load(&self, key: &RelayInvocationKey) -> Result<RelayInvocationState, Self::Error> {
        let stream_id = key.stream_id();
        self.load_stream_id(&stream_id).await
    }
}

impl<S> DeciderJournal<S>
where
    S: StreamRead<str> + Sync,
{
    pub async fn load_stream_id(&self, stream_id: &str) -> Result<RelayInvocationState, RelayJournalError> {
        let response = self
            .store
            .read_stream(ReadStreamRequest {
                stream_id,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(|error| RelayJournalError::Read(Box::new(error)))?;
        let mut state = RelayInvocationState::default();
        for event in &response.events {
            if let EventDecodeOutcome::Decoded(event) = event
                .decode::<RelayInvocationEvent>()
                .map_err(|error| RelayJournalError::Decode(Box::new(error)))?
            {
                state = state
                    .evolve(&event)
                    .map_err(|error| RelayJournalError::Evolve(Box::new(error)))?;
            }
        }
        if let Some(fence) = &self.restore_fence {
            let current_epoch = fence.current().await.map_err(RelayJournalError::RestoreFence)?;
            if state.phase() != RelayPhase::Missing && state.restore_epoch() != current_epoch {
                return Err(RelayJournalError::RestoreEpochMismatch {
                    state_epoch: state.restore_epoch(),
                    current_epoch,
                });
            }
        }
        Ok(state)
    }
}

#[derive(Clone, Debug)]
pub struct RelaySubjects {
    prefix: String,
    scope: SubjectScope,
}

impl RelaySubjects {
    pub fn new(prefix: impl Into<String>) -> Result<Self, JournalError> {
        let prefix = prefix.into();
        let scope = SubjectScope::new(prefix.as_str())?;
        Ok(Self { prefix, scope })
    }
}

impl StreamSubjectResolver<str> for RelaySubjects {
    type Error = JournalError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &str,
    ) -> Result<SubjectState, Self::Error> {
        let subject = StreamSubject::new(format!("{}.{}", self.prefix, stream_id))?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

pub type JetStreamRelayJournal = DeciderJournal<JetStreamStore<RelaySubjects>>;

pub fn jetstream_journal(
    js: jetstream::Context,
    events_stream: jetstream::stream::Stream,
    snapshots: kv::Store,
    prefix: impl Into<String>,
    restore_fence: RestoreFence,
) -> Result<JetStreamRelayJournal, JournalError> {
    let resolver = RelaySubjects::new(prefix)?;
    Ok(DeciderJournal::with_restore_fence(
        JetStreamStore::builder(js, events_stream, snapshots).with_subject_resolver(resolver),
        restore_fence,
    ))
}

/// Provisions the protected stream and snapshot bucket, verifies the stream
/// that actually exists and the restore fence, then builds the journal.
pub async fn provision_jetstream_journal(
    js: &jetstream::Context,
    stream: StreamConfig,
    snapshots: kv::Config,
    prefix: impl Into<String>,
    restore_fence: RestoreFence,
) -> Result<JetStreamRelayJournal, JournalError> {
    let stream = ensure_stream(js, stream).await?;
    require_protected_history(&stream.cached_info().config)?;
    let snapshots = ensure_bucket(js, snapshots).await?;
    restore_fence.current().await?;
    jetstream_journal(js.clone(), stream, snapshots, prefix, restore_fence)
}
