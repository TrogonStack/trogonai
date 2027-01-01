use std::str::FromStr;

use buffa::Message as _;
use buffa::MessageName as _;
use trogon_decider::Evolve as _;
use trogon_decider_runtime::{
    AppendFailure, CommandError, CommandExecution, CommandId, DecisionError, ReadFrom, ReadStreamRequest, StoreError,
    StreamAppend, StreamEvent, StreamPosition, StreamRead,
};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuthorizationAttemptRef, CredentialResourceParent, StagePromotionProtection,
};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_credentials_proto::v1alpha1::{
    CredentialTokenSetPromoted, PromoteTokenBundle, StageTokenBundle, credential_event,
};

use super::commands::{
    CloseStageCommand, DestroyStageMaterialCommand, ProtectStagePromotionCommand, RecordStageCleanupDebtCommand,
    StageTokenBundleCommand,
};
use super::error::{StageCommandError, StageStoreError};
use super::state::StagedCredentialState;
use crate::broker_credential_history::{
    CredentialHistoryEvent, CredentialHistoryStore, PromoteTokenSet, ReconnectTokenSet, credential_history_stream_id,
};

macro_rules! execute_stage {
    ($self:expr, $command:expr, $command_id:expr, $expected:expr) => {{
        let result = CommandExecution::new($self.history.inner(), $command)
            .with_command_id($command_id)
            .with_expected_revision($expected)
            .execute()
            .await;
        match result {
            Ok(result) => Ok(result.stream_position.as_u64()),
            Err(CommandError::Decision(DecisionError::Terminal { .. })) => {
                Err(StageStoreError::Command(StageCommandError::NotStaged))
            }
            Err(CommandError::Decision(DecisionError::Rejected(error))) => Err(StageStoreError::Command(error)),
            Err(CommandError::Store(StoreError::Append(error))) => {
                Err(match $self.history.inner().classify_append_failure(&error) {
                    AppendFailure::WriteConflict => StageStoreError::Conflict,
                    AppendFailure::Fatal => StageStoreError::Append(error.to_string()),
                })
            }
            Err(error) => Err(StageStoreError::Append(error.to_string())),
        }
    }};
}

macro_rules! execute_live {
    ($self:expr, $command:expr, $command_id:expr, $expected:expr) => {{
        let result = CommandExecution::new($self.history.inner(), $command)
            .with_command_id($command_id)
            .with_expected_revision($expected)
            .execute()
            .await;
        match result {
            Ok(result) => Ok(result.stream_position.as_u64()),
            Err(CommandError::Decision(DecisionError::Rejected(error))) => {
                Err(StageStoreError::LiveHistory(error.to_string()))
            }
            Err(CommandError::Store(StoreError::Append(error))) => {
                Err(match $self.history.inner().classify_append_failure(&error) {
                    AppendFailure::WriteConflict => StageStoreError::Conflict,
                    AppendFailure::Fatal => StageStoreError::Append(error.to_string()),
                })
            }
            Err(error) => Err(StageStoreError::LiveHistory(error.to_string())),
        }
    }};
}

/// The folded staged state and the stream position it was read at.
#[derive(Clone, Debug)]
pub struct StageSnapshot {
    pub state: StagedCredentialState,
    pub revision: Option<StreamPosition>,
    pub stream_id: String,
    /// The stream position of the protection append, when present.
    pub protection_revision: Option<u64>,
    /// The stream position of the close append, when present.
    pub closure_revision: Option<u64>,
    pub events: Vec<StreamEvent>,
}

impl StageSnapshot {
    pub fn present(&self) -> Option<&super::state::StagedCredential> {
        self.state.present()
    }

    pub fn revision_u64(&self) -> Option<u64> {
        self.revision.map(StreamPosition::as_u64)
    }
}

/// One live `CredentialTokenSetPromoted` record.
#[derive(Clone, Debug, PartialEq)]
pub struct LivePromotion {
    pub secret_ref: SecretRef,
    pub connection_id: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionId,
    pub attempt_ref: AuthorizationAttemptRef,
    pub staged_secret_ref: SecretRef,
    pub bundle_generation: u64,
    pub bundle: trogonai_secrets_credentials_proto::v1alpha1::TokenBundle,
    pub resource_parent: CredentialResourceParent,
    pub promotion_protection: StagePromotionProtection,
    pub stream_position: u64,
}

/// Reads and appends the staged and live credential streams.
#[derive(Clone)]
pub struct StageStore<S> {
    history: CredentialHistoryStore<S>,
}

impl<S> StageStore<S> {
    pub fn new(history: CredentialHistoryStore<S>) -> Self {
        Self { history }
    }

    pub fn history(&self) -> &CredentialHistoryStore<S> {
        &self.history
    }
}

impl<S> StageStore<S>
where
    S: StreamRead<str> + StreamAppend<str>,
{
    /// Loads and folds one staged stream.
    pub async fn load_by_secret_ref(&self, secret_ref: &SecretRef) -> Result<StageSnapshot, StageStoreError> {
        let stream_id = credential_history_stream_id(self.history.resource_parent(), secret_ref)
            .map_err(|error| StageStoreError::InvalidStreamId(error.to_string()))?;
        let response = self
            .history
            .inner()
            .read_stream(ReadStreamRequest {
                stream_id: &stream_id,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(|error| StageStoreError::Read(error.to_string()))?;
        let mut state = StagedCredentialState::default();
        let mut protection_revision = None;
        let mut closure_revision = None;
        for event in &response.events {
            let Some(decoded) = event
                .decode::<CredentialHistoryEvent>()
                .map_err(|error| StageStoreError::Decode(error.to_string()))?
            else {
                return Err(StageStoreError::UnsupportedEvent);
            };
            match decoded.as_proto().event.as_ref() {
                Some(credential_event::Event::StagePromotionProtected(_)) => {
                    protection_revision = Some(event.stream_position.as_u64());
                }
                Some(credential_event::Event::StagePromoted(_) | credential_event::Event::StageDiscarded(_)) => {
                    closure_revision = Some(event.stream_position.as_u64());
                }
                _ => {}
            }
            state = state
                .evolve(&decoded)
                .map_err(|error| StageStoreError::Evolve(error.to_string()))?;
        }
        if let Some(staged) = state.present()
            && (staged.secret_ref != *secret_ref || staged.resource_parent != *self.history.resource_parent())
        {
            return Err(StageStoreError::ScopeMismatch);
        }
        Ok(StageSnapshot {
            state,
            revision: response.current_position,
            stream_id,
            protection_revision,
            closure_revision,
            events: response.events,
        })
    }

    /// Loads the staged stream derived from `attempt_ref`.
    pub async fn load_by_attempt(
        &self,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<StageSnapshot, StageStoreError> {
        let attempt_id = attempt_ref
            .attempt_id
            .as_option()
            .ok_or_else(|| StageStoreError::InvalidStreamId("attempt id is required".to_owned()))?;
        self.load_by_secret_ref(&super::staged_secret_ref_for_attempt(attempt_id))
            .await
    }

    /// Appends the staged genesis event.
    pub async fn stage_token_bundle(
        &self,
        command: StageTokenBundle,
        command_id: CommandId,
    ) -> Result<u64, StageStoreError> {
        let secret_ref = command
            .secret_ref
            .as_option()
            .ok_or_else(|| StageStoreError::InvalidStreamId("secret_ref is required".to_owned()))?;
        let stream_id = credential_history_stream_id(self.history.resource_parent(), secret_ref)
            .map_err(|error| StageStoreError::InvalidStreamId(error.to_string()))?;
        let command = StageTokenBundleCommand { stream_id, command };
        execute_stage!(self, &command, command_id, None)
    }

    /// Appends the promotion protection and returns its stream position.
    pub async fn protect(
        &self,
        command: trogonai_secrets_credentials_proto::v1alpha1::ProtectStagePromotion,
        command_id: CommandId,
        expected_revision: Option<StreamPosition>,
    ) -> Result<u64, StageStoreError> {
        let secret_ref = command
            .secret_ref
            .as_option()
            .ok_or_else(|| StageStoreError::InvalidStreamId("secret_ref is required".to_owned()))?;
        let stream_id = credential_history_stream_id(self.history.resource_parent(), secret_ref)
            .map_err(|error| StageStoreError::InvalidStreamId(error.to_string()))?;
        let command = ProtectStagePromotionCommand { stream_id, command };
        execute_stage!(self, &command, command_id, expected_revision)
    }

    /// Appends the stage close.
    pub async fn close(
        &self,
        command: CloseStageCommand,
        command_id: CommandId,
        expected_revision: Option<StreamPosition>,
    ) -> Result<u64, StageStoreError> {
        execute_stage!(self, &command, command_id, expected_revision)
    }

    /// Appends the staged material destruction record.
    pub async fn destroy(
        &self,
        command: DestroyStageMaterialCommand,
        command_id: CommandId,
        expected_revision: Option<StreamPosition>,
    ) -> Result<u64, StageStoreError> {
        execute_stage!(self, &command, command_id, expected_revision)
    }

    /// Appends a staged cleanup obligation.
    pub async fn record_cleanup_debt(
        &self,
        command: RecordStageCleanupDebtCommand,
        command_id: CommandId,
        expected_revision: Option<StreamPosition>,
    ) -> Result<u64, StageStoreError> {
        execute_stage!(self, &command, command_id, expected_revision)
    }

    /// Finds the live promotion for `protection`, if it was committed.
    pub async fn find_live_promotion(
        &self,
        live_secret_ref: &SecretRef,
        protection: &StagePromotionProtection,
    ) -> Result<Option<LivePromotion>, StageStoreError> {
        let stream_id = credential_history_stream_id(self.history.resource_parent(), live_secret_ref)
            .map_err(|error| StageStoreError::InvalidStreamId(error.to_string()))?;
        let response = self
            .history
            .inner()
            .read_stream(ReadStreamRequest {
                stream_id: &stream_id,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(|error| StageStoreError::Read(error.to_string()))?;
        for event in &response.events {
            if event.event.r#type != CredentialTokenSetPromoted::FULL_NAME {
                continue;
            }
            let promoted = CredentialTokenSetPromoted::decode_from_slice(&event.event.content)
                .map_err(|error| StageStoreError::Decode(error.to_string()))?;
            if promoted.promotion_protection.as_option() != Some(protection) {
                continue;
            }
            return Ok(Some(LivePromotion {
                secret_ref: promoted.secret_ref.into_option().unwrap_or_default(),
                connection_id: promoted.connection_id.into_option().unwrap_or_default(),
                attempt_ref: promoted.attempt_ref.into_option().unwrap_or_default(),
                staged_secret_ref: promoted.staged_secret_ref.into_option().unwrap_or_default(),
                bundle_generation: promoted.bundle_generation,
                bundle: promoted.bundle.into_option().unwrap_or_default(),
                resource_parent: promoted.resource_parent.into_option().unwrap_or_default(),
                promotion_protection: promoted.promotion_protection.into_option().unwrap_or_default(),
                stream_position: event.stream_position.as_u64(),
            }));
        }
        Ok(None)
    }

    /// Appends the live promotion at generation 1 or the reconnect successor.
    /// Commits against the live history revision that authorized the material write.
    pub async fn append_live_promotion(
        &self,
        command: PromoteTokenBundle,
        expected_revision: Option<StreamPosition>,
        command_id: CommandId,
    ) -> Result<u64, StageStoreError> {
        let live_secret_ref = command
            .secret_ref
            .as_option()
            .cloned()
            .ok_or_else(|| StageStoreError::InvalidStreamId("live secret_ref is required".to_owned()))?;
        let stream_id = credential_history_stream_id(self.history.resource_parent(), &live_secret_ref)
            .map_err(|error| StageStoreError::InvalidStreamId(error.to_string()))?;
        match expected_revision {
            None => {
                let command = PromoteTokenSet { stream_id, command };
                execute_live!(self, &command, command_id, None)
            }
            Some(revision) => {
                let command = ReconnectTokenSet { stream_id, command };
                execute_live!(self, &command, command_id, Some(revision))
            }
        }
    }

    pub fn resource_parent(&self) -> &CredentialResourceParent {
        self.history.resource_parent()
    }
}

pub(crate) fn command_id(namespace: &str, parts: &[&[u8]]) -> Result<CommandId, StageStoreError> {
    let namespace = CommandId::from_str(namespace)
        .map_err(|_| StageStoreError::InvalidStreamId("command namespace is invalid".to_owned()))?
        .as_uuid();
    let mut key = Vec::new();
    for part in parts {
        key.extend_from_slice(&(part.len() as u64).to_be_bytes());
        key.extend_from_slice(part);
    }
    Ok(CommandId::derive(&namespace, &key))
}

mod constants;
pub(crate) use constants::CLEANUP_COMMAND_NAMESPACE;
pub(crate) use constants::CLOSE_COMMAND_NAMESPACE;
pub(crate) use constants::DESTROY_COMMAND_NAMESPACE;
pub(crate) use constants::PROMOTE_COMMAND_NAMESPACE;
pub(crate) use constants::PROTECT_COMMAND_NAMESPACE;
pub(crate) use constants::STAGE_COMMAND_NAMESPACE;
