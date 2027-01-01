use async_nats::jetstream::{self, stream};
use trogon_decider::{Decider, Evolve};
use trogon_decider_nats::{
    JetStreamStore, ProtectedHistoryError, StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope,
    SubjectScopeError, SubjectState, require_protected_history, subject_current_position,
};
use trogon_decider_runtime::{
    AppendStreamRequest, AppendStreamResponse, DeciderRuntime, Native, ReadFrom, ReadStreamRequest, ReadStreamResponse,
    StreamAppend, StreamEvent, StreamPosition, StreamRead,
};

use super::history::{
    ExecutorRegistrationCommandError, ExecutorRegistrationEvent, ExecutorRegistrationState, IssueExecutorRegistration,
    WithdrawExecutorRegistration,
};
use super::{
    AuthoritativeExecutorRegistration, ExecutorRegistrationKey, ExecutorRegistrationOwner,
    ExecutorRegistrationOwnerError,
};
use crate::broker::store::{RestoreFence, RestoreFenceError, hex};

mod codec;

mod constants;

pub use constants::EXECUTOR_REGISTRATION_SUBJECT_PREFIX;

/// Defines the event stream owned by the trusted executor provisioner.
pub fn executor_registration_stream_config(name: impl Into<String>) -> stream::Config {
    stream::Config {
        name: name.into(),
        subjects: vec![format!("{EXECUTOR_REGISTRATION_SUBJECT_PREFIX}.>")],
        allow_atomic_publish: true,
        deny_delete: true,
        deny_purge: true,
        ..Default::default()
    }
}

/// Opens the protected event history owned by the trusted executor provisioner.
#[derive(Clone)]
pub struct JetStreamExecutorRegistrationOwner {
    history: RegistrationHistory,
    restore: RestoreFence,
}

impl JetStreamExecutorRegistrationOwner {
    /// Opens existing authority storage. The fence comes from the independent restore authority.
    pub async fn open(
        history: &jetstream::Context,
        stream_name: &str,
        snapshots_bucket: &str,
        restore: RestoreFence,
    ) -> Result<Self, ExecutorRegistrationStoreError> {
        let events = history.get_stream(stream_name).await?;
        let config = &events.cached_info().config;
        require_protected_history(config)?;
        if config.subjects != [format!("{EXECUTOR_REGISTRATION_SUBJECT_PREFIX}.>")]
            || config.mirror.is_some()
            || config.sources.as_ref().is_some_and(|sources| !sources.is_empty())
            || config.republish.is_some()
        {
            return Err(ExecutorRegistrationStoreError::InvalidHistory);
        }
        let snapshots = history.get_key_value(snapshots_bucket).await?;
        let scope = SubjectScope::new(EXECUTOR_REGISTRATION_SUBJECT_PREFIX)?;
        let store = JetStreamStore::builder(history.clone(), events, snapshots)
            .with_subject_resolver(RegistrationSubjects(scope));
        restore.current().await?;
        Ok(Self {
            history: RegistrationHistory(store),
            restore,
        })
    }

    /// Appends an attested registration supplied by the protected writer.
    pub async fn issue(
        &self,
        expected_revision: u64,
        registration: AuthoritativeExecutorRegistration,
    ) -> Result<StreamPosition, ExecutorRegistrationStoreError> {
        let stream_id = stream_id(&registration.tenant_id.value, &registration.principal_id.value)?;
        let fence = registration.recovery_fence;
        let command = IssueExecutorRegistration::new(stream_id, expected_revision, registration)
            .map_err(|error| ExecutorRegistrationStoreError::Command(Box::new(error)))?;
        self.execute(&command, fence).await
    }

    /// Withdraws exactly the registration and revision observed by the protected writer.
    pub async fn withdraw(
        &self,
        expected_revision: u64,
        registration: AuthoritativeExecutorRegistration,
    ) -> Result<StreamPosition, ExecutorRegistrationStoreError> {
        let stream_id = stream_id(&registration.tenant_id.value, &registration.principal_id.value)?;
        let fence = registration.recovery_fence;
        let command = WithdrawExecutorRegistration::new(stream_id, expected_revision, registration)
            .map_err(|error| ExecutorRegistrationStoreError::Command(Box::new(error)))?;
        self.execute(&command, fence).await
    }

    async fn execute<C>(&self, command: &C, fence: u64) -> Result<StreamPosition, ExecutorRegistrationStoreError>
    where
        C: Decider<
                StreamId = str,
                State = ExecutorRegistrationState,
                Event = ExecutorRegistrationEvent,
                DecideError = ExecutorRegistrationCommandError,
            > + Sync,
    {
        self.require_current_fence(fence).await?;
        let result = DeciderRuntime::new(&self.history, Native)
            .execute(command)
            .await
            .map_err(|error| ExecutorRegistrationStoreError::Command(Box::new(error)))?;
        self.require_current_fence(fence).await?;
        Ok(result.stream_position)
    }

    async fn require_current_fence(&self, fence: u64) -> Result<(), ExecutorRegistrationStoreError> {
        if self.restore.current().await? != fence {
            return Err(ExecutorRegistrationStoreError::StaleFence);
        }
        Ok(())
    }
}

impl ExecutorRegistrationOwner for JetStreamExecutorRegistrationOwner {
    async fn current(
        &self,
        key: ExecutorRegistrationKey,
    ) -> Result<Option<AuthoritativeExecutorRegistration>, ExecutorRegistrationOwnerError> {
        self.load_current(&key)
            .await
            .map_err(|_| ExecutorRegistrationOwnerError::Unavailable)
    }
}

impl JetStreamExecutorRegistrationOwner {
    async fn load_current(
        &self,
        key: &ExecutorRegistrationKey,
    ) -> Result<Option<AuthoritativeExecutorRegistration>, ExecutorRegistrationStoreError> {
        let stream_id = stream_id(&key.tenant_id.value, &key.principal_id.value)?;
        let history = self
            .history
            .read_stream(ReadStreamRequest {
                stream_id: &stream_id,
                from: ReadFrom::Beginning,
            })
            .await?;
        let mut state = ExecutorRegistrationState::default();
        for event in &history.events {
            state = state
                .evolve(&decode(event)?)
                .map_err(|_| ExecutorRegistrationStoreError::InvalidHistory)?;
        }
        let epoch = self.restore.current().await?;
        if let Some(registration) = state.current()
            && registration.recovery_fence != epoch
        {
            return Err(ExecutorRegistrationStoreError::StaleFence);
        }
        Ok(state.current().cloned())
    }
}

#[derive(Clone)]
struct RegistrationHistory(JetStreamStore<RegistrationSubjects>);

impl StreamRead<str> for RegistrationHistory {
    type Error = ExecutorRegistrationStoreError;

    async fn read_stream(&self, request: ReadStreamRequest<'_, str>) -> Result<ReadStreamResponse, Self::Error> {
        let id = request.stream_id;
        let result = self
            .0
            .read_stream(request)
            .await
            .map_err(|error| ExecutorRegistrationStoreError::Read(Box::new(error)))?;
        for event in &result.events {
            let key = decode(event)?.key();
            if stream_id(&key.tenant_id.value, &key.principal_id.value)? != id {
                return Err(ExecutorRegistrationStoreError::InvalidHistory);
            }
        }
        Ok(result)
    }
}

impl StreamAppend<str> for RegistrationHistory {
    type Error = ExecutorRegistrationStoreError;

    async fn append_stream(&self, request: AppendStreamRequest<'_, str>) -> Result<AppendStreamResponse, Self::Error> {
        self.0
            .append_stream(request)
            .await
            .map_err(|error| ExecutorRegistrationStoreError::Append(Box::new(error)))
    }
}

fn decode(event: &StreamEvent) -> Result<ExecutorRegistrationEvent, ExecutorRegistrationStoreError> {
    match event.decode::<ExecutorRegistrationEvent>() {
        Ok(Some(event)) => Ok(event),
        Ok(None) | Err(_) => Err(ExecutorRegistrationStoreError::InvalidHistory),
    }
}

fn stream_id(tenant: &str, principal: &str) -> Result<String, ExecutorRegistrationStoreError> {
    if tenant.is_empty() || principal.is_empty() {
        return Err(ExecutorRegistrationStoreError::InvalidIdentity);
    }
    Ok(format!("{}.{}", hex(tenant.as_bytes()), hex(principal.as_bytes())))
}

#[derive(Clone)]
struct RegistrationSubjects(SubjectScope);

impl StreamSubjectResolver<str> for RegistrationSubjects {
    type Error = ExecutorRegistrationStoreError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.0)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &stream::Stream,
        stream_id: &str,
    ) -> Result<SubjectState, Self::Error> {
        let subject = StreamSubject::new(format!("{}{stream_id}", self.0.as_prefix()))?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ExecutorRegistrationStoreError {
    #[error("executor registration history is unavailable")]
    Stream(#[from] jetstream::context::GetStreamError),
    #[error("executor registration history does not preserve its events")]
    Unprotected(#[from] ProtectedHistoryError),
    #[error("executor registration history is invalid")]
    InvalidHistory,
    #[error("executor registration authority has an invalid identity")]
    InvalidIdentity,
    #[error("executor registration snapshot bucket is unavailable")]
    Snapshots(#[from] jetstream::context::KeyValueError),
    #[error("executor registration history subject scope is invalid")]
    Scope(#[from] SubjectScopeError),
    #[error("executor registration history subject is invalid")]
    Subject(#[from] async_nats::SubjectError),
    #[error("executor registration subject position is unavailable")]
    Position(#[from] StreamStoreError),
    #[error("executor registration restore authority is unavailable")]
    Restore(#[from] RestoreFenceError),
    #[error("executor registration does not belong to the current restore epoch")]
    StaleFence,
    #[error("executor registration history could not be read")]
    Read(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("executor registration event could not be appended")]
    Append(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("executor registration command failed")]
    Command(#[source] Box<dyn std::error::Error + Send + Sync>),
}

#[cfg(test)]
mod tests;
