use std::collections::BTreeSet;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use buffa::{Message as _, MessageField, MessageName as _};
use buffa_types::google::protobuf::Timestamp;
use trogon_decider_runtime::{
    CommandExecution, CommandId, EventId, ReadFrom, ReadStreamRequest, StreamAppend, StreamEvent, StreamRead,
};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionHealthReason, CredentialOperationId,
};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_credentials_proto::v1alpha1::{
    CommitRefresh, CredentialInvalidated, CredentialLifecycle, CredentialRefreshCommitted, CredentialRefreshDispatched,
    DispatchRefresh, InvalidateCredential, RecordRefreshOutcomeUnknown, RefreshRejectionReason, RejectRefresh,
    TokenBundle,
};

use crate::broker_material::{
    AuthorityWidened, DurableRefreshDispatch, RecoveryOutcome, RefreshDispatch, RefreshJournal, RefreshRejectedRecord,
    RefreshRejection,
};

use super::commands::{
    CommitRefreshCommand, DispatchRefreshCommand, InvalidateCredentialCommand, RecordRefreshOutcomeUnknownCommand,
    RejectRefreshCommand,
};
use super::error::{CredentialHistoryCommandError, CredentialHistoryStoreError, CredentialJournalError};
use super::store::{CredentialHistorySnapshot, CredentialHistoryStore, credential_history_stream_id};

fn command_id(
    namespace: &str,
    secret_ref: &SecretRef,
    operation_id: &CredentialOperationId,
) -> Result<CommandId, CredentialJournalError> {
    let namespace = CommandId::from_str(namespace)
        .map_err(|_| CredentialJournalError::CommandIdentity)?
        .as_uuid();
    let mut key = Vec::with_capacity(secret_ref.id.len() + operation_id.value.len() + 1);
    key.extend_from_slice(secret_ref.id.as_bytes());
    key.push(0);
    key.extend_from_slice(operation_id.value.as_bytes());
    Ok(CommandId::derive(&namespace, &key))
}

fn expected_revision(
    snapshot: &CredentialHistorySnapshot,
) -> Result<trogon_decider_runtime::StreamPosition, CredentialJournalError> {
    snapshot.revision.ok_or(CredentialJournalError::MissingRevision)
}

fn append_error(error: impl std::fmt::Display) -> CredentialJournalError {
    CredentialJournalError::Store(CredentialHistoryStoreError::Append(error.to_string()))
}

fn read_error(error: impl std::fmt::Display) -> CredentialJournalError {
    CredentialJournalError::Store(CredentialHistoryStoreError::Read(error.to_string()))
}

fn timestamp(time: SystemTime) -> Result<Timestamp, CredentialJournalError> {
    let duration = time
        .duration_since(UNIX_EPOCH)
        .map_err(|_| CredentialJournalError::Invalid("timestamp is before the epoch".to_owned()))?;
    Ok(Timestamp {
        seconds: i64::try_from(duration.as_secs())
            .map_err(|_| CredentialJournalError::Invalid("timestamp is out of range".to_owned()))?,
        nanos: i32::try_from(duration.subsec_nanos())
            .map_err(|_| CredentialJournalError::Invalid("timestamp is out of range".to_owned()))?,
        ..Default::default()
    })
}

fn validate_secret_ref(secret_ref: &SecretRef) -> Result<(), CredentialJournalError> {
    if super::state::is_valid_secret_ref(secret_ref) {
        Ok(())
    } else {
        Err(CredentialJournalError::Invalid(
            "secret_ref is not a 43 character base64url identifier".to_owned(),
        ))
    }
}

fn validate_operation_id(operation_id: &CredentialOperationId) -> Result<(), CredentialJournalError> {
    if operation_id.value.is_empty() {
        return Err(CredentialJournalError::Invalid("operation_id is empty".to_owned()));
    }
    Ok(())
}

fn dispatch_recorded(
    events: &[StreamEvent],
    operation_id: &CredentialOperationId,
) -> Result<bool, CredentialJournalError> {
    for event in events {
        if event.event.r#type != CredentialRefreshDispatched::FULL_NAME {
            continue;
        }
        let recorded = CredentialRefreshDispatched::decode_from_slice(&event.event.content)
            .map_err(CredentialJournalError::DecodeRefreshEvent)?;
        if recorded.operation_id.as_option() == Some(operation_id) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn match_committed_replay(events: &[StreamEvent], intended: &CommitRefresh) -> Result<bool, CredentialJournalError> {
    for event in events {
        if event.event.r#type != CredentialRefreshCommitted::FULL_NAME {
            continue;
        }
        let recorded = CredentialRefreshCommitted::decode_from_slice(&event.event.content)
            .map_err(CredentialJournalError::DecodeRefreshEvent)?;
        if recorded.operation_id == intended.operation_id {
            if recorded.secret_ref == intended.secret_ref
                && recorded.resource_parent == intended.resource_parent
                && recorded.bundle_generation == intended.bundle_generation
                && recorded.bundle == intended.bundle
            {
                return Ok(true);
            }
            return Err(CredentialJournalError::CommitIntentConflict);
        }
    }
    Ok(false)
}

impl<S> CredentialHistoryStore<S>
where
    S: StreamRead<str> + StreamAppend<str>,
{
    pub(crate) async fn load_refresh_recovery_outcome(
        &self,
        secret_ref: &SecretRef,
        operation_id: &CredentialOperationId,
        expected_bundle_generation: u64,
        fence: u64,
    ) -> Result<Option<RecoveryOutcome>, CredentialJournalError> {
        let (snapshot, events) = self.load_with_events(secret_ref).await?;
        let Some(credential) = snapshot.present() else {
            return Ok(None);
        };
        if credential.unsettled_refresh.is_set() {
            return Ok(None);
        }
        let Some(dispatch_index) = events
            .iter()
            .rposition(|event| event.event.r#type == CredentialRefreshDispatched::FULL_NAME)
        else {
            return Ok(None);
        };
        let dispatch = CredentialRefreshDispatched::decode_from_slice(&events[dispatch_index].event.content)
            .map_err(CredentialJournalError::DecodeRefreshEvent)?;
        if dispatch.operation_id.as_option() != Some(operation_id)
            || dispatch.expected_bundle_generation != expected_bundle_generation
            || dispatch.fence != fence
        {
            return Ok(None);
        }
        let (namespace, event_type, outcome) = match credential.lifecycle.as_known() {
            Some(CredentialLifecycle::Active) => {
                let Some(bundle_generation) = expected_bundle_generation.checked_add(1) else {
                    return Ok(None);
                };
                if credential.bundle_generation != Some(bundle_generation) {
                    return Ok(None);
                }
                (
                    COMMIT_NAMESPACE,
                    CredentialRefreshCommitted::FULL_NAME,
                    RecoveryOutcome::Committed { bundle_generation },
                )
            }
            Some(CredentialLifecycle::Unusable) => {
                let namespace = match credential.invalidation_reason.and_then(|reason| reason.as_known()) {
                    Some(ConnectionHealthReason::RefreshOutcomeLost) => OUTCOME_LOST_NAMESPACE,
                    Some(ConnectionHealthReason::AuthorityWidened) => AUTHORITY_WIDENED_NAMESPACE,
                    _ => return Ok(None),
                };
                (
                    namespace,
                    CredentialInvalidated::FULL_NAME,
                    RecoveryOutcome::ReconnectRequired,
                )
            }
            _ => return Ok(None),
        };
        // Invalidation does not carry an operation ID. Its Decider event ID
        // proves that the command for this dispatch caused the terminal state.
        let expected_event_id = command_id(namespace, secret_ref, operation_id)?.event_id(0);
        Ok(events[dispatch_index + 1..]
            .iter()
            .rfind(|event| event.event.r#type == event_type)
            .filter(|event| event.event.id == expected_event_id)
            .map(|_| outcome))
    }

    pub(crate) async fn append_refresh_outcome_lost(
        &self,
        secret_ref: SecretRef,
        operation_id: CredentialOperationId,
        expected_bundle_generation: u64,
        fence: u64,
    ) -> Result<(), CredentialJournalError> {
        let snapshot = self.load(&secret_ref).await?;
        let unsettled = snapshot
            .present()
            .and_then(|credential| credential.unsettled_refresh.as_option())
            .ok_or(CredentialHistoryCommandError::OperationMismatch)?;
        if !unsettled.outcome_unknown
            || unsettled.operation_id.as_option() != Some(&operation_id)
            || unsettled.expected_bundle_generation != expected_bundle_generation
            || unsettled.fence != fence
        {
            return Err(CredentialHistoryCommandError::OperationMismatch.into());
        }
        let command_id = command_id(OUTCOME_LOST_NAMESPACE, &secret_ref, &operation_id)?;
        let revision = expected_revision(&snapshot)?;
        let command = InvalidateCredentialCommand {
            stream_id: snapshot.stream_id,
            command: InvalidateCredential {
                secret_ref: MessageField::some(secret_ref),
                reason: ConnectionHealthReason::RefreshOutcomeLost.into(),
                resource_parent: MessageField::some(self.resource_parent().clone()),
            },
        };
        CommandExecution::new(self.inner(), &command)
            .with_command_id(command_id)
            .with_expected_revision(Some(revision))
            .execute()
            .await
            .map_err(append_error)?;
        Ok(())
    }

    async fn command_already_appended(
        &self,
        stream_id: &str,
        command_id: CommandId,
    ) -> Result<bool, CredentialJournalError> {
        let response = self
            .inner()
            .read_stream(ReadStreamRequest {
                stream_id,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(read_error)?;
        let event_ids: BTreeSet<EventId> = (0..response.events.len())
            .map(|index| command_id.event_id(index))
            .collect();
        Ok(response.events.iter().any(|event| event_ids.contains(&event.event.id)))
    }

    async fn append_dispatched_inner(
        &self,
        dispatch: RefreshDispatch,
    ) -> Result<DurableRefreshDispatch, CredentialJournalError> {
        validate_secret_ref(&dispatch.secret_ref)?;
        validate_operation_id(&dispatch.operation_id)?;
        if dispatch.expected_bundle_generation == 0 || dispatch.fence == 0 {
            return Err(CredentialJournalError::Invalid(
                "refresh generation and fence must be positive".to_owned(),
            ));
        }
        let stream_id = credential_history_stream_id(self.resource_parent(), &dispatch.secret_ref)?;
        let command_id = command_id(DISPATCH_NAMESPACE, &dispatch.secret_ref, &dispatch.operation_id)?;
        let (snapshot, events) = self.load_with_events(&dispatch.secret_ref).await?;
        if dispatch_recorded(&events, &dispatch.operation_id)? {
            return Err(CredentialJournalError::DispatchAlreadyRecorded);
        }
        let credential = snapshot.present().ok_or(CredentialHistoryStoreError::ScopeMismatch)?;
        if credential.kind.as_known()
            != Some(trogonai_secrets_credentials_proto::v1alpha1::CredentialKind::OauthTokenSet)
            || credential.purpose.as_known()
                != Some(trogonai_secrets_credentials_proto::v1alpha1::CredentialPurpose::Live)
            || credential.lifecycle.as_known()
                != Some(trogonai_secrets_credentials_proto::v1alpha1::CredentialLifecycle::Active)
        {
            return Err(CredentialHistoryCommandError::NotActive.into());
        }
        if credential.unsettled_refresh.is_set() {
            return Err(CredentialHistoryCommandError::RefreshPending.into());
        }
        if credential.bundle_generation != Some(dispatch.expected_bundle_generation) {
            return Err(CredentialHistoryCommandError::GenerationMismatch.into());
        }
        if dispatch.fence <= credential.last_fence.unwrap_or_default() {
            return Err(CredentialHistoryCommandError::StaleFence.into());
        }
        let command = DispatchRefreshCommand {
            stream_id: stream_id.clone(),
            command: DispatchRefresh {
                secret_ref: MessageField::some(dispatch.secret_ref.clone()),
                operation_id: MessageField::some(dispatch.operation_id.clone()),
                expected_bundle_generation: dispatch.expected_bundle_generation,
                fence: dispatch.fence,
                trigger: dispatch.trigger.into(),
                redispatch: MessageField::default(),
                resource_parent: credential
                    .resource_parent
                    .as_option()
                    .cloned()
                    .map(MessageField::some)
                    .unwrap_or_default(),
                sender_expires_at: MessageField::some(timestamp(dispatch.sender_expires_at)?),
            },
        };
        CommandExecution::new(self.inner(), &command)
            .with_command_id(command_id)
            .with_expected_revision(Some(expected_revision(&snapshot)?))
            .execute()
            .await
            .map_err(append_error)?;
        Ok(DurableRefreshDispatch::from_durable_append(dispatch))
    }

    pub(crate) async fn append_committed_inner(
        &self,
        secret_ref: SecretRef,
        operation_id: CredentialOperationId,
        bundle_generation: u64,
        bundle: TokenBundle,
        recovery_settlement: bool,
    ) -> Result<(), CredentialJournalError> {
        validate_secret_ref(&secret_ref)?;
        validate_operation_id(&operation_id)?;
        if bundle_generation <= 1 {
            return Err(CredentialJournalError::Invalid(
                "committed bundle generation must be greater than one".to_owned(),
            ));
        }
        let stream_id = credential_history_stream_id(self.resource_parent(), &secret_ref)?;
        let command_id = command_id(COMMIT_NAMESPACE, &secret_ref, &operation_id)?;
        let (snapshot, events) = self.load_with_events(&secret_ref).await?;
        let command = CommitRefreshCommand {
            stream_id,
            command: CommitRefresh {
                secret_ref: MessageField::some(secret_ref),
                operation_id: MessageField::some(operation_id),
                bundle_generation,
                bundle: MessageField::some(bundle),
                resource_parent: MessageField::some(self.resource_parent().clone()),
                recovery_settlement,
            },
        };
        if match_committed_replay(&events, &command.command)? {
            return Ok(());
        }
        CommandExecution::new(self.inner(), &command)
            .with_command_id(command_id)
            .with_expected_revision(Some(expected_revision(&snapshot)?))
            .execute()
            .await
            .map_err(append_error)?;
        Ok(())
    }

    pub(crate) async fn append_outcome_unknown_inner(
        &self,
        secret_ref: SecretRef,
        operation_id: CredentialOperationId,
        expected: Option<(u64, u64)>,
        sender_expiry_observed_at: Option<SystemTime>,
    ) -> Result<(), CredentialJournalError> {
        validate_secret_ref(&secret_ref)?;
        validate_operation_id(&operation_id)?;
        let stream_id = credential_history_stream_id(self.resource_parent(), &secret_ref)?;
        let command_id = command_id(OUTCOME_UNKNOWN_NAMESPACE, &secret_ref, &operation_id)?;
        if self.command_already_appended(&stream_id, command_id).await? {
            return Ok(());
        }
        let snapshot = self.load(&secret_ref).await?;
        let credential = snapshot
            .present()
            .ok_or(CredentialHistoryCommandError::OperationMismatch)?;
        let unsettled = credential
            .unsettled_refresh
            .as_option()
            .ok_or(CredentialHistoryCommandError::OperationMismatch)?;
        if unsettled.operation_id.as_option() != Some(&operation_id) {
            return Err(CredentialHistoryCommandError::OperationMismatch.into());
        }
        if let Some((expected_generation, fence)) = expected
            && (unsettled.expected_bundle_generation != expected_generation || unsettled.fence != fence)
        {
            return Err(CredentialHistoryCommandError::OperationMismatch.into());
        }
        if unsettled.outcome_unknown {
            return Ok(());
        }
        let command = RecordRefreshOutcomeUnknownCommand {
            stream_id: stream_id.clone(),
            command: RecordRefreshOutcomeUnknown {
                secret_ref: MessageField::some(secret_ref.clone()),
                operation_id: MessageField::some(operation_id.clone()),
                expected_bundle_generation: expected
                    .map(|(generation, _)| generation)
                    .unwrap_or(unsettled.expected_bundle_generation),
                fence: expected.map(|(_, fence)| fence).unwrap_or(unsettled.fence),
                sender_expiry_observed_at: match sender_expiry_observed_at {
                    Some(observed_at) => MessageField::some(timestamp(observed_at)?),
                    None => MessageField::default(),
                },
                resource_parent: MessageField::some(self.resource_parent().clone()),
            },
        };
        if let Err(error) = CommandExecution::new(self.inner(), &command)
            .with_command_id(command_id)
            .with_expected_revision(Some(expected_revision(&snapshot)?))
            .execute()
            .await
        {
            if self
                .command_already_appended(&stream_id, command_id)
                .await
                .unwrap_or(false)
            {
                return Ok(());
            }
            if let Ok(snapshot) = self.load(&secret_ref).await
                && let Some(credential) = snapshot.present()
                && let Some(unsettled) = credential.unsettled_refresh.as_option()
                && unsettled.operation_id.as_option() == Some(&operation_id)
                && expected.is_none_or(|(generation, fence)| {
                    unsettled.expected_bundle_generation == generation && unsettled.fence == fence
                })
                && unsettled.outcome_unknown
            {
                return Ok(());
            }
            return Err(append_error(error));
        }
        Ok(())
    }

    async fn append_rejected_inner(&self, record: RefreshRejectedRecord) -> Result<(), CredentialJournalError> {
        validate_secret_ref(&record.secret_ref)?;
        validate_operation_id(&record.operation_id)?;
        let stream_id = credential_history_stream_id(self.resource_parent(), &record.secret_ref)?;
        let command_id = command_id(REJECTED_NAMESPACE, &record.secret_ref, &record.operation_id)?;
        if self.command_already_appended(&stream_id, command_id).await? {
            return Ok(());
        }
        let snapshot = self.load(&record.secret_ref).await?;
        let (reason, provider_error, retry_after) = match record.rejection {
            RefreshRejection::InvalidGrant => (RefreshRejectionReason::InvalidGrant, None, None),
            RefreshRejection::ProviderRateLimited { retry_after } => (
                RefreshRejectionReason::ProviderRateLimited,
                None,
                retry_after.map(Into::into),
            ),
            RefreshRejection::ProviderUnreachable => (RefreshRejectionReason::ProviderUnreachable, None, None),
            RefreshRejection::ClientAuthenticationRejected => {
                (RefreshRejectionReason::ClientAuthenticationRejected, None, None)
            }
            RefreshRejection::ProviderRejected { error } => {
                (RefreshRejectionReason::ProviderRejected, Some(error), None)
            }
        };
        let command = RejectRefreshCommand {
            stream_id: stream_id.clone(),
            command: RejectRefresh {
                secret_ref: MessageField::some(record.secret_ref),
                operation_id: MessageField::some(record.operation_id),
                reason: reason.into(),
                provider_error: provider_error.map(Into::into),
                retry_after: retry_after.map(MessageField::some).unwrap_or_default(),
                resource_parent: MessageField::some(self.resource_parent().clone()),
            },
        };
        CommandExecution::new(self.inner(), &command)
            .with_command_id(command_id)
            .with_expected_revision(Some(expected_revision(&snapshot)?))
            .execute()
            .await
            .map_err(append_error)?;
        Ok(())
    }

    async fn append_authority_widened_inner(&self, record: AuthorityWidened) -> Result<(), CredentialJournalError> {
        validate_secret_ref(&record.secret_ref)?;
        validate_operation_id(&record.operation_id)?;
        let stream_id = credential_history_stream_id(self.resource_parent(), &record.secret_ref)?;
        let command_id = command_id(AUTHORITY_WIDENED_NAMESPACE, &record.secret_ref, &record.operation_id)?;
        if self.command_already_appended(&stream_id, command_id).await? {
            return Ok(());
        }
        let snapshot = self.load(&record.secret_ref).await?;
        let unsettled_operation = snapshot
            .present()
            .and_then(|credential| credential.unsettled_refresh.as_option())
            .and_then(|refresh| refresh.operation_id.as_option());
        if unsettled_operation != Some(&record.operation_id) {
            return Err(CredentialHistoryCommandError::OperationMismatch.into());
        }
        let command = InvalidateCredentialCommand {
            stream_id: stream_id.clone(),
            command: InvalidateCredential {
                secret_ref: MessageField::some(record.secret_ref),
                reason: ConnectionHealthReason::AuthorityWidened.into(),
                resource_parent: MessageField::some(self.resource_parent().clone()),
            },
        };
        CommandExecution::new(self.inner(), &command)
            .with_command_id(command_id)
            .with_expected_revision(Some(expected_revision(&snapshot)?))
            .execute()
            .await
            .map_err(append_error)?;
        Ok(())
    }
}

impl<S> RefreshJournal for CredentialHistoryStore<S>
where
    S: StreamRead<str> + StreamAppend<str>,
{
    type Error = CredentialJournalError;

    async fn append_dispatched(&self, dispatch: RefreshDispatch) -> Result<DurableRefreshDispatch, Self::Error> {
        self.append_dispatched_inner(dispatch).await
    }

    async fn append_committed(
        &self,
        secret_ref: SecretRef,
        operation_id: CredentialOperationId,
        bundle_generation: u64,
        bundle: TokenBundle,
    ) -> Result<(), Self::Error> {
        self.append_committed_inner(secret_ref, operation_id, bundle_generation, bundle, false)
            .await
    }

    async fn append_outcome_unknown(
        &self,
        secret_ref: SecretRef,
        operation_id: CredentialOperationId,
    ) -> Result<(), Self::Error> {
        self.append_outcome_unknown_inner(secret_ref, operation_id, None, None)
            .await
    }

    async fn append_rejected(&self, record: RefreshRejectedRecord) -> Result<(), Self::Error> {
        self.append_rejected_inner(record).await
    }

    async fn append_authority_widened(&self, record: AuthorityWidened) -> Result<(), Self::Error> {
        self.append_authority_widened_inner(record).await
    }
}

mod constants;
use constants::AUTHORITY_WIDENED_NAMESPACE;
use constants::COMMIT_NAMESPACE;
use constants::DISPATCH_NAMESPACE;
use constants::OUTCOME_LOST_NAMESPACE;
use constants::OUTCOME_UNKNOWN_NAMESPACE;
use constants::REJECTED_NAMESPACE;
