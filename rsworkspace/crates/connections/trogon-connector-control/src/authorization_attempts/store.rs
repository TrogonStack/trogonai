use async_nats::jetstream::{self, kv};
use trogon_decider::{Decider, Evolve as _};
use trogon_decider_nats::{
    JetStreamStore, ProtectedHistoryError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectScopeError,
    SubjectState, require_protected_history, subject_current_position,
};
use trogon_decider_runtime::{
    CommandError, CommandExecution, CommandId, EventDecodeOutcome, EventEncode as _, EventType as _, ReadFrom,
    ReadStreamRequest, ReadStreamResponse, StreamEvent, StreamRead,
};
use trogonai_proto::connections::types::v1alpha1 as types;

use super::decider::{
    AttemptTransition, AuthorizationAttemptCommandError, AuthorizationAttemptEvent, AuthorizationAttemptState,
    BeginAuthorization,
};

#[derive(Debug, thiserror::Error)]
pub enum AuthorizationAttemptStoreError {
    #[error("authorization attempt history is not protected: {0}")]
    Unprotected(#[from] ProtectedHistoryError),
    #[error("invalid authorization attempt subject: {0}")]
    Subject(#[from] async_nats::SubjectError),
    #[error("invalid authorization attempt subject scope: {0}")]
    Scope(#[from] SubjectScopeError),
    #[error("authorization attempt stream id is not subject-safe: {0}")]
    InvalidStreamId(String),
    #[error("authorization attempt event stream does not cover the attempt subject scope")]
    EventSubjectScope,
    #[error("read authorization attempt history: {0}")]
    Read(String),
    #[error("append authorization attempt history: {0}")]
    Append(String),
    #[error("decode authorization attempt event: {0}")]
    Decode(String),
    #[error("evolve authorization attempt state: {0}")]
    Evolve(String),
    #[error("authorization attempt history contains an unknown event type")]
    UnknownEvent,
    #[error("authorization attempt history belongs to another attempt or project")]
    IdentityMismatch,
    #[error("authorization attempt stream already records different intent")]
    Conflict,
    #[error("authorization attempt command was rejected: {0}")]
    Command(#[from] AuthorizationAttemptCommandError),
}

#[derive(Clone)]
pub struct AuthorizationAttemptSubjects {
    prefix: String,
    project_id: String,
    scope: SubjectScope,
}

impl AuthorizationAttemptSubjects {
    pub fn new(
        prefix: impl Into<String>,
        parent: &types::ProjectResourceParent,
    ) -> Result<Self, AuthorizationAttemptStoreError> {
        let prefix = prefix.into();
        let scope = SubjectScope::new(prefix.as_str())?;
        let project_id = parent
            .project_id
            .as_option()
            .map(|id| id.value.clone())
            .filter(|id| !id.is_empty())
            .ok_or_else(|| AuthorizationAttemptStoreError::InvalidStreamId("missing project id".to_owned()))?;
        Ok(Self {
            prefix,
            project_id,
            scope,
        })
    }

    fn subject(&self, attempt_id: &str) -> Result<StreamSubject, AuthorizationAttemptStoreError> {
        if attempt_id.is_empty() || attempt_id.contains(['.', '*', '>', '\t', '\n', '\r', ' ']) {
            return Err(AuthorizationAttemptStoreError::InvalidStreamId(attempt_id.to_owned()));
        }
        Ok(StreamSubject::new(format!(
            "{}.{}.{}",
            self.prefix,
            hex::encode(&self.project_id),
            hex::encode(attempt_id)
        ))?)
    }
}

impl StreamSubjectResolver<str> for AuthorizationAttemptSubjects {
    type Error = AuthorizationAttemptStoreError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events: &jetstream::stream::Stream,
        stream_id: &str,
    ) -> Result<SubjectState, Self::Error> {
        let subject = self.subject(stream_id)?;
        let current_position = subject_current_position(events, &subject)
            .await
            .map_err(|error| AuthorizationAttemptStoreError::Read(error.to_string()))?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

#[derive(Clone)]
pub struct AuthorizationAttemptStore {
    inner: JetStreamStore<AuthorizationAttemptSubjects>,
    project_id: String,
}

impl AuthorizationAttemptStore {
    pub fn new(
        js: jetstream::Context,
        events: jetstream::stream::Stream,
        snapshots: kv::Store,
        prefix: impl Into<String>,
        parent: &types::ProjectResourceParent,
    ) -> Result<Self, AuthorizationAttemptStoreError> {
        let subjects = AuthorizationAttemptSubjects::new(prefix, parent)?;
        let config = &events.cached_info().config;
        require_protected_history(config)?;
        if !config.subjects.contains(&subjects.scope.pattern()) {
            return Err(AuthorizationAttemptStoreError::EventSubjectScope);
        }
        let project_id = subjects.project_id.clone();
        Ok(Self {
            inner: JetStreamStore::builder(js, events, snapshots).with_subject_resolver(subjects),
            project_id,
        })
    }

    fn require_project(
        &self,
        parent: Option<&types::ProjectResourceParent>,
    ) -> Result<(), AuthorizationAttemptStoreError> {
        if parent
            .and_then(|parent| parent.project_id.as_option())
            .map(|id| id.value.as_str())
            != Some(self.project_id.as_str())
        {
            return Err(AuthorizationAttemptStoreError::IdentityMismatch);
        }
        Ok(())
    }

    pub async fn load(
        &self,
        attempt_id: &str,
    ) -> Result<(AuthorizationAttemptState, Option<u64>), AuthorizationAttemptStoreError> {
        let response = self.read_history(attempt_id).await?;
        let revision = response.current_position.map(|position| position.as_u64());
        let state = replay(&response.events)?;
        if let Some(attempt) = state.present() {
            self.require_project(attempt.resource_parent.as_option())?;
            if attempt.attempt_id.as_option().map(|id| id.value.as_str()) != Some(attempt_id) {
                return Err(AuthorizationAttemptStoreError::IdentityMismatch);
            }
        }
        Ok((state, revision))
    }

    pub async fn begin(
        &self,
        command_id: CommandId,
        command: &BeginAuthorization,
    ) -> Result<u64, AuthorizationAttemptStoreError> {
        self.require_project(command.0.resource_parent.as_option())?;
        let attempt_id = command.stream_id();
        if let Some(revision) = self.recover_command(attempt_id, command_id, command, None).await? {
            return Ok(revision);
        }
        match CommandExecution::new(&self.inner, command)
            .with_command_id(command_id)
            .execute()
            .await
        {
            Ok(result) => Ok(result.stream_position.as_u64()),
            Err(error) => self
                .recover_command(attempt_id, command_id, command, None)
                .await?
                .ok_or_else(|| match error {
                    CommandError::AlreadyTerminal(_) => {
                        AuthorizationAttemptStoreError::Command(AuthorizationAttemptCommandError::LifecycleConflict)
                    }
                    CommandError::Decide(error) => AuthorizationAttemptStoreError::Command(error),
                    other => AuthorizationAttemptStoreError::Append(other.to_string()),
                }),
        }
    }

    pub async fn transition(
        &self,
        command_id: CommandId,
        command: &AttemptTransition,
        expected_revision: u64,
    ) -> Result<u64, AuthorizationAttemptStoreError> {
        self.require_project(command.parent())?;
        let attempt_id = command.stream_id();
        let expected = trogon_decider_runtime::StreamPosition::try_new(expected_revision)
            .map_err(|error| AuthorizationAttemptStoreError::Append(error.to_string()))?;
        if let Some(revision) = self
            .recover_command(attempt_id, command_id, command, Some(expected_revision))
            .await?
        {
            return Ok(revision);
        }
        match CommandExecution::new(&self.inner, command)
            .with_command_id(command_id)
            .with_expected_revision(Some(expected))
            .execute()
            .await
        {
            Ok(result) => Ok(result.stream_position.as_u64()),
            Err(error) => self
                .recover_command(attempt_id, command_id, command, Some(expected_revision))
                .await?
                .ok_or_else(|| match error {
                    CommandError::AlreadyTerminal(_) => {
                        AuthorizationAttemptStoreError::Command(AuthorizationAttemptCommandError::LifecycleConflict)
                    }
                    CommandError::Decide(error) => AuthorizationAttemptStoreError::Command(error),
                    other => AuthorizationAttemptStoreError::Append(other.to_string()),
                }),
        }
    }

    pub async fn recover(
        &self,
        attempt_id: &str,
        command_id: CommandId,
    ) -> Result<Option<u64>, AuthorizationAttemptStoreError> {
        let response = self.read_history(attempt_id).await?;
        Ok(response
            .events
            .iter()
            .find(|event| event.event.id == command_id.event_id(0))
            .map(|event| event.stream_position.as_u64()))
    }

    async fn recover_command<C>(
        &self,
        attempt_id: &str,
        command_id: CommandId,
        command: &C,
        expected_revision: Option<u64>,
    ) -> Result<Option<u64>, AuthorizationAttemptStoreError>
    where
        C: Decider<
                State = AuthorizationAttemptState,
                Event = AuthorizationAttemptEvent,
                DecideError = AuthorizationAttemptCommandError,
            > + Sync,
    {
        let response = self.read_history(attempt_id).await?;
        let event_id = command_id.event_id(0);
        let Some((index, event)) = response
            .events
            .iter()
            .enumerate()
            .find(|(_, event)| event.event.id == event_id)
        else {
            return Ok(None);
        };
        let preceding = &response.events[..index];
        if preceding.last().map(|prior| prior.stream_position.as_u64()) != expected_revision {
            return Err(AuthorizationAttemptStoreError::Conflict);
        }
        let before = replay(preceding)?;
        let expected = decided_event(&before, command).map_err(|_| AuthorizationAttemptStoreError::Conflict)?;
        let event_type = expected
            .event_type()
            .map_err(|error| AuthorizationAttemptStoreError::Decode(error.to_string()))?;
        let content = expected
            .encode()
            .map_err(|error| AuthorizationAttemptStoreError::Decode(error.to_string()))?;
        if event.event.r#type != event_type || event.event.content != content {
            return Err(AuthorizationAttemptStoreError::Conflict);
        }
        Ok(Some(event.stream_position.as_u64()))
    }

    async fn read_history(&self, attempt_id: &str) -> Result<ReadStreamResponse, AuthorizationAttemptStoreError> {
        self.inner
            .read_stream(ReadStreamRequest {
                stream_id: attempt_id,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(|error| AuthorizationAttemptStoreError::Read(error.to_string()))
    }
}

fn replay(events: &[StreamEvent]) -> Result<AuthorizationAttemptState, AuthorizationAttemptStoreError> {
    let mut state = AuthorizationAttemptState::default();
    for event in events {
        match event
            .decode::<AuthorizationAttemptEvent>()
            .map_err(|error| AuthorizationAttemptStoreError::Decode(error.to_string()))?
        {
            EventDecodeOutcome::Decoded(event) => {
                state = state
                    .evolve(&event)
                    .map_err(|error| AuthorizationAttemptStoreError::Evolve(error.to_string()))?;
            }
            EventDecodeOutcome::Skipped => return Err(AuthorizationAttemptStoreError::UnknownEvent),
        }
    }
    Ok(state)
}

#[allow(
    clippy::disallowed_methods,
    reason = "recovery must re-decide the recorded prefix to prove the same command produced the event"
)]
fn decided_event<C>(
    state: &AuthorizationAttemptState,
    command: &C,
) -> Result<AuthorizationAttemptEvent, AuthorizationAttemptStoreError>
where
    C: Decider<
            State = AuthorizationAttemptState,
            Event = AuthorizationAttemptEvent,
            DecideError = AuthorizationAttemptCommandError,
        >,
{
    let state = trogon_decider::Active::try_new(state).map_err(|_| AuthorizationAttemptStoreError::Conflict)?;
    match C::decide(state, command)? {
        trogon_decider::Decision::Events(events) => events
            .into_vec()
            .into_iter()
            .next()
            .ok_or(AuthorizationAttemptStoreError::Conflict),
        _ => Err(AuthorizationAttemptStoreError::Conflict),
    }
}

pub trait AttemptStore {
    type Error: std::error::Error + Send + Sync + 'static;

    fn load_attempt(
        &self,
        parent: &types::ProjectResourceParent,
        attempt_id: &str,
    ) -> impl Future<Output = Result<(AuthorizationAttemptState, Option<u64>), Self::Error>> + Send;

    fn begin_attempt(
        &self,
        command_id: CommandId,
        command: BeginAuthorization,
    ) -> impl Future<Output = Result<u64, Self::Error>> + Send;

    fn transition_attempt(
        &self,
        command_id: CommandId,
        command: AttemptTransition,
        expected_revision: u64,
    ) -> impl Future<Output = Result<u64, Self::Error>> + Send;

    fn recover_attempt_command(
        &self,
        parent: &types::ProjectResourceParent,
        attempt_id: &str,
        command_id: CommandId,
    ) -> impl Future<Output = Result<Option<u64>, Self::Error>> + Send;
}

impl AttemptStore for AuthorizationAttemptStore {
    type Error = AuthorizationAttemptStoreError;

    async fn load_attempt(
        &self,
        parent: &types::ProjectResourceParent,
        attempt_id: &str,
    ) -> Result<(AuthorizationAttemptState, Option<u64>), Self::Error> {
        self.require_project(Some(parent))?;
        self.load(attempt_id).await
    }

    async fn begin_attempt(&self, command_id: CommandId, command: BeginAuthorization) -> Result<u64, Self::Error> {
        self.begin(command_id, &command).await
    }

    async fn transition_attempt(
        &self,
        command_id: CommandId,
        command: AttemptTransition,
        expected_revision: u64,
    ) -> Result<u64, Self::Error> {
        self.transition(command_id, &command, expected_revision).await
    }

    async fn recover_attempt_command(
        &self,
        parent: &types::ProjectResourceParent,
        attempt_id: &str,
        command_id: CommandId,
    ) -> Result<Option<u64>, Self::Error> {
        self.require_project(Some(parent))?;
        self.recover(attempt_id, command_id).await
    }
}
