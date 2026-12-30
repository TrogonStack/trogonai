use async_nats::jetstream::{self, kv};
use trogon_decider::{Decider, Evolve as _};
use trogon_decider_nats::{
    JetStreamStore, JetStreamStoreError, ProtectedHistoryError, StreamSubject, StreamSubjectResolver, SubjectScope,
    SubjectScopeError, SubjectState, require_protected_history, subject_current_position,
};
use trogon_decider_runtime::{
    CommandExecution, CommandId, EventDecodeOutcome, EventEncode as _, EventType as _, ReadFrom, ReadStreamRequest,
    ReadStreamResponse, StreamEvent, StreamPosition, StreamRead,
};
use trogonai_proto::connections::account_claims::v1alpha1 as v1;
use trogonai_proto::connections::types::v1alpha1 as types;

use super::decider::{
    BindProviderAccount, ClaimTransition, HoldProviderAccount, HoldProvisionedAccount,
    ProviderAccountClaimCommandError, ProviderAccountClaimEvent, ProviderAccountClaimState, ReholdProviderAccount,
    ReleaseProviderAccount,
};

#[derive(Debug, thiserror::Error)]
pub enum ProviderAccountClaimStoreError {
    #[error("provider account claim history is not protected: {0}")]
    Unprotected(#[from] ProtectedHistoryError),
    #[error("invalid provider account claim subject: {0}")]
    Subject(#[from] async_nats::SubjectError),
    #[error("invalid provider account claim subject scope: {0}")]
    Scope(#[from] SubjectScopeError),
    #[error("provider account claim stream id is not subject-safe: {0}")]
    InvalidStreamId(String),
    #[error("provider account claim event stream does not cover the claim subject scope")]
    EventSubjectScope,
    #[error("read provider account claim history: {0}")]
    Read(String),
    #[error("append provider account claim history: {0}")]
    Append(String),
    #[error("decode provider account claim event: {0}")]
    Decode(String),
    #[error("evolve provider account claim state: {0}")]
    Evolve(String),
    #[error("provider account claim history contains an unknown event type")]
    UnknownEvent,
    #[error("provider account claim history belongs to another claim or project")]
    IdentityMismatch,
    #[error("provider account claim stream already records different intent")]
    Conflict,
    #[error("another connection holds or is bound to this provider account")]
    AlreadyHeld,
    #[error("provider account claim command was rejected: {0}")]
    Command(#[from] ProviderAccountClaimCommandError),
}

#[derive(Clone)]
pub struct ProviderAccountClaimSubjects {
    prefix: String,
    project_id: String,
    scope: SubjectScope,
}

impl ProviderAccountClaimSubjects {
    pub fn new(
        prefix: impl Into<String>,
        parent: &types::ProjectResourceParent,
    ) -> Result<Self, ProviderAccountClaimStoreError> {
        let prefix = prefix.into();
        let scope = SubjectScope::new(prefix.as_str())?;
        let project_id = parent
            .project_id
            .as_option()
            .map(|id| id.value.clone())
            .filter(|id| !id.is_empty())
            .ok_or_else(|| ProviderAccountClaimStoreError::InvalidStreamId("missing project id".to_owned()))?;
        Ok(Self {
            prefix,
            project_id,
            scope,
        })
    }

    fn subject(&self, claim_id: &str) -> Result<StreamSubject, ProviderAccountClaimStoreError> {
        if claim_id.is_empty() || claim_id.contains(['.', '*', '>', '\t', '\n', '\r', ' ']) {
            return Err(ProviderAccountClaimStoreError::InvalidStreamId(claim_id.to_owned()));
        }
        Ok(StreamSubject::new(format!(
            "{}.{}.{}",
            self.prefix,
            hex::encode(&self.project_id),
            hex::encode(claim_id)
        ))?)
    }
}

impl StreamSubjectResolver<str> for ProviderAccountClaimSubjects {
    type Error = ProviderAccountClaimStoreError;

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
            .map_err(|error| ProviderAccountClaimStoreError::Read(error.to_string()))?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

#[derive(Clone)]
pub struct ProviderAccountClaimStore {
    inner: JetStreamStore<ProviderAccountClaimSubjects>,
    project_id: String,
}

impl ProviderAccountClaimStore {
    pub fn new(
        js: jetstream::Context,
        events: jetstream::stream::Stream,
        snapshots: kv::Store,
        prefix: impl Into<String>,
        parent: &types::ProjectResourceParent,
    ) -> Result<Self, ProviderAccountClaimStoreError> {
        let subjects = ProviderAccountClaimSubjects::new(prefix, parent)?;
        let config = &events.cached_info().config;
        require_protected_history(config)?;
        if !config.subjects.contains(&subjects.scope.pattern()) {
            return Err(ProviderAccountClaimStoreError::EventSubjectScope);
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
    ) -> Result<(), ProviderAccountClaimStoreError> {
        if parent
            .and_then(|parent| parent.project_id.as_option())
            .map(|id| id.value.as_str())
            != Some(self.project_id.as_str())
        {
            return Err(ProviderAccountClaimStoreError::IdentityMismatch);
        }
        Ok(())
    }

    fn scoped_command_id(&self, command_id: CommandId, claim_id: &str) -> CommandId {
        // JetStream deduplicates Nats-Msg-Id across the whole stream, not per
        // subject, so the caller's command id must be scoped to the exact
        // custody project and claim before it becomes an event id.
        let mut key = Vec::with_capacity(16 + self.project_id.len() + claim_id.len());
        key.extend_from_slice(&(self.project_id.len() as u64).to_be_bytes());
        key.extend_from_slice(self.project_id.as_bytes());
        key.extend_from_slice(&(claim_id.len() as u64).to_be_bytes());
        key.extend_from_slice(claim_id.as_bytes());
        CommandId::derive(&command_id.as_uuid(), &key)
    }

    pub async fn load(
        &self,
        claim_id: &str,
    ) -> Result<(ProviderAccountClaimState, Option<u64>), ProviderAccountClaimStoreError> {
        let response = self.read_history(claim_id).await?;
        let revision = response.current_position.map(|position| position.as_u64());
        let state = replay(&response.events)?;
        if let Some(claim) = state.present() {
            self.require_project(claim.resource_parent.as_option())?;
            if claim.claim_id.as_option().map(|id| id.value.as_str()) != Some(claim_id) {
                return Err(ProviderAccountClaimStoreError::IdentityMismatch);
            }
        }
        Ok((state, revision))
    }

    pub async fn hold(
        &self,
        command_id: CommandId,
        command: &HoldProviderAccount,
    ) -> Result<u64, ProviderAccountClaimStoreError> {
        self.require_project(command.0.resource_parent.as_option())?;
        let claim_id = command.stream_id();
        let scoped_command_id = self.scoped_command_id(command_id, claim_id);
        if let Some(revision) = self.recover_command(claim_id, command_id, command, None).await? {
            return Ok(revision);
        }
        match CommandExecution::new(&self.inner, command)
            .with_command_id(scoped_command_id)
            .execute()
            .await
        {
            Ok(result) => Ok(result.stream_position().as_u64()),
            Err(error) => {
                if let Some(revision) = self.recover_command(claim_id, command_id, command, None).await? {
                    return Ok(revision);
                }
                Err(match error {
                    trogon_decider_runtime::CommandError::Decide(ProviderAccountClaimCommandError::AlreadyHeld) => {
                        ProviderAccountClaimStoreError::AlreadyHeld
                    }
                    trogon_decider_runtime::CommandError::Decide(error) => {
                        ProviderAccountClaimStoreError::Command(error)
                    }
                    trogon_decider_runtime::CommandError::Append(
                        JetStreamStoreError::OptimisticConcurrencyConflict(_),
                    ) => ProviderAccountClaimStoreError::AlreadyHeld,
                    other => ProviderAccountClaimStoreError::Append(other.to_string()),
                })
            }
        }
    }

    pub async fn hold_provisioned(
        &self,
        command_id: CommandId,
        command: &HoldProvisionedAccount,
    ) -> Result<u64, ProviderAccountClaimStoreError> {
        let parent = command
            .0
            .provisioning
            .as_option()
            .and_then(|provisioning| provisioning.connection.as_option())
            .and_then(|connection| connection.resource_parent.as_option())
            .ok_or_else(|| {
                ProviderAccountClaimStoreError::InvalidStreamId("missing provisioning resource parent".to_owned())
            })?;
        self.require_project(Some(parent))?;
        let claim_id = command.stream_id();
        let scoped_command_id = self.scoped_command_id(command_id, claim_id);
        if let Some(revision) = self.recover_command(claim_id, command_id, command, None).await? {
            return Ok(revision);
        }
        match CommandExecution::new(&self.inner, command)
            .with_command_id(scoped_command_id)
            .execute()
            .await
        {
            Ok(result) => Ok(result.stream_position().as_u64()),
            Err(error) => {
                if let Some(revision) = self.recover_command(claim_id, command_id, command, None).await? {
                    return Ok(revision);
                }
                Err(match error {
                    trogon_decider_runtime::CommandError::Decide(ProviderAccountClaimCommandError::AlreadyHeld) => {
                        ProviderAccountClaimStoreError::AlreadyHeld
                    }
                    trogon_decider_runtime::CommandError::Decide(error) => {
                        ProviderAccountClaimStoreError::Command(error)
                    }
                    trogon_decider_runtime::CommandError::Append(
                        JetStreamStoreError::OptimisticConcurrencyConflict(_),
                    ) => ProviderAccountClaimStoreError::AlreadyHeld,
                    other => ProviderAccountClaimStoreError::Append(other.to_string()),
                })
            }
        }
    }

    pub async fn rehold(
        &self,
        command_id: CommandId,
        command: &ReholdProviderAccount,
        expected_revision: u64,
    ) -> Result<u64, ProviderAccountClaimStoreError> {
        self.require_project(command.0.resource_parent.as_option())?;
        let claim_id = command.stream_id();
        let expected = StreamPosition::try_new(expected_revision)
            .map_err(|error| ProviderAccountClaimStoreError::Append(error.to_string()))?;
        let scoped_command_id = self.scoped_command_id(command_id, claim_id);
        if let Some(revision) = self
            .recover_command(claim_id, command_id, command, Some(expected_revision))
            .await?
        {
            return Ok(revision);
        }
        match CommandExecution::new(&self.inner, command)
            .with_command_id(scoped_command_id)
            .with_expected_revision(Some(expected))
            .execute()
            .await
        {
            Ok(result) => Ok(result.stream_position().as_u64()),
            Err(error) => {
                if let Some(revision) = self
                    .recover_command(claim_id, command_id, command, Some(expected_revision))
                    .await?
                {
                    return Ok(revision);
                }
                Err(match error {
                    trogon_decider_runtime::CommandError::Decide(ProviderAccountClaimCommandError::AlreadyHeld) => {
                        ProviderAccountClaimStoreError::AlreadyHeld
                    }
                    trogon_decider_runtime::CommandError::Decide(error) => {
                        ProviderAccountClaimStoreError::Command(error)
                    }
                    trogon_decider_runtime::CommandError::Append(
                        JetStreamStoreError::OptimisticConcurrencyConflict(_),
                    ) => match self.load(claim_id).await {
                        Ok((state, _))
                            if matches!(
                                state.lifecycle(),
                                Some(
                                    v1::ProviderAccountClaimLifecycle::Held | v1::ProviderAccountClaimLifecycle::Bound
                                )
                            ) =>
                        {
                            ProviderAccountClaimStoreError::AlreadyHeld
                        }
                        _ => ProviderAccountClaimStoreError::Conflict,
                    },
                    other => ProviderAccountClaimStoreError::Append(other.to_string()),
                })
            }
        }
    }

    pub async fn transition(
        &self,
        command_id: CommandId,
        command: &ClaimTransition,
        expected_revision: u64,
    ) -> Result<u64, ProviderAccountClaimStoreError> {
        self.require_project(command.parent())?;
        let claim_id = command.stream_id();
        let expected = StreamPosition::try_new(expected_revision)
            .map_err(|error| ProviderAccountClaimStoreError::Append(error.to_string()))?;
        let scoped_command_id = self.scoped_command_id(command_id, claim_id);
        if let Some(revision) = self
            .recover_command(claim_id, command_id, command, Some(expected_revision))
            .await?
        {
            return Ok(revision);
        }
        match CommandExecution::new(&self.inner, command)
            .with_command_id(scoped_command_id)
            .with_expected_revision(Some(expected))
            .execute()
            .await
        {
            Ok(result) => Ok(result.stream_position().as_u64()),
            Err(error) => {
                if let Some(revision) = self
                    .recover_command(claim_id, command_id, command, Some(expected_revision))
                    .await?
                {
                    return Ok(revision);
                }
                Err(match error {
                    trogon_decider_runtime::CommandError::Decide(error) => {
                        ProviderAccountClaimStoreError::Command(error)
                    }
                    trogon_decider_runtime::CommandError::Append(
                        JetStreamStoreError::OptimisticConcurrencyConflict(_),
                    ) => ProviderAccountClaimStoreError::Conflict,
                    other => ProviderAccountClaimStoreError::Append(other.to_string()),
                })
            }
        }
    }

    pub async fn bind(
        &self,
        command_id: CommandId,
        command: &BindProviderAccount,
        expected_revision: u64,
    ) -> Result<u64, ProviderAccountClaimStoreError> {
        self.transition(command_id, &ClaimTransition::Bind(command.0.clone()), expected_revision)
            .await
    }

    pub async fn release(
        &self,
        command_id: CommandId,
        command: &ReleaseProviderAccount,
        expected_revision: u64,
    ) -> Result<u64, ProviderAccountClaimStoreError> {
        self.transition(
            command_id,
            &ClaimTransition::Release(command.0.clone()),
            expected_revision,
        )
        .await
    }

    pub async fn recover(
        &self,
        claim_id: &str,
        command_id: CommandId,
    ) -> Result<Option<u64>, ProviderAccountClaimStoreError> {
        let response = self.read_history(claim_id).await?;
        let event_id = self.scoped_command_id(command_id, claim_id).event_id(0);
        Ok(response
            .events
            .iter()
            .find(|event| event.event.id == event_id)
            .map(|event| event.stream_position.as_u64()))
    }

    async fn recover_command<C>(
        &self,
        claim_id: &str,
        command_id: CommandId,
        command: &C,
        expected_revision: Option<u64>,
    ) -> Result<Option<u64>, ProviderAccountClaimStoreError>
    where
        C: Decider<
                State = ProviderAccountClaimState,
                Event = ProviderAccountClaimEvent,
                DecideError = ProviderAccountClaimCommandError,
            > + Sync,
    {
        let response = self.read_history(claim_id).await?;
        let event_id = self.scoped_command_id(command_id, claim_id).event_id(0);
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
            return Err(ProviderAccountClaimStoreError::Conflict);
        }
        let before = replay(preceding)?;
        let expected = decided_event(&before, command).map_err(|_| ProviderAccountClaimStoreError::Conflict)?;
        let event_type = expected
            .event_type()
            .map_err(|error| ProviderAccountClaimStoreError::Decode(error.to_string()))?;
        let content = expected
            .encode()
            .map_err(|error| ProviderAccountClaimStoreError::Decode(error.to_string()))?;
        if event.event.r#type != event_type || event.event.content != content {
            return Err(ProviderAccountClaimStoreError::Conflict);
        }
        Ok(Some(event.stream_position.as_u64()))
    }

    async fn read_history(&self, claim_id: &str) -> Result<ReadStreamResponse, ProviderAccountClaimStoreError> {
        self.inner
            .read_stream(ReadStreamRequest {
                stream_id: claim_id,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(|error| ProviderAccountClaimStoreError::Read(error.to_string()))
    }
}

fn replay(events: &[StreamEvent]) -> Result<ProviderAccountClaimState, ProviderAccountClaimStoreError> {
    let mut state = ProviderAccountClaimState::default();
    for event in events {
        match event
            .decode::<ProviderAccountClaimEvent>()
            .map_err(|error| ProviderAccountClaimStoreError::Decode(error.to_string()))?
        {
            EventDecodeOutcome::Decoded(event) => {
                state = state
                    .evolve(&event)
                    .map_err(|error| ProviderAccountClaimStoreError::Evolve(error.to_string()))?;
            }
            EventDecodeOutcome::Skipped => return Err(ProviderAccountClaimStoreError::UnknownEvent),
        }
    }
    Ok(state)
}

#[allow(
    clippy::disallowed_methods,
    reason = "recovery must re-decide the recorded prefix to prove the same command produced the event"
)]
fn decided_event<C>(
    state: &ProviderAccountClaimState,
    command: &C,
) -> Result<ProviderAccountClaimEvent, ProviderAccountClaimStoreError>
where
    C: Decider<
            State = ProviderAccountClaimState,
            Event = ProviderAccountClaimEvent,
            DecideError = ProviderAccountClaimCommandError,
        >,
{
    let state = trogon_decider::Active::try_new(state).unwrap_or_else(|error| match error.outcome {});
    match C::decide(state, command)? {
        trogon_decider::Decision::Events(events) => events
            .into_vec()
            .into_iter()
            .next()
            .ok_or(ProviderAccountClaimStoreError::Conflict),
        _ => Err(ProviderAccountClaimStoreError::Conflict),
    }
}
