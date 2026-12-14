//! Operator-scoped lifecycle management for the model request route.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use buffa::Message;
use serde::Serialize;
use tokio::io::AsyncWriteExt;
use trogon_decider::{Decider, evaluate_decision};
use trogon_decider_runtime::{CommandId, StreamPosition};
use trogon_nats::NatsConfig;
use trogon_provider_gateway::provider_connection::commands::domain::ProviderValidationId;
use trogon_provider_gateway::provider_connection::commands::{
    ActivateProviderConnection, ProviderConnectionState, RegisterProviderConnection, RevokeProviderConnection,
};
use trogon_provider_gateway::provider_connection::credential_release::ModelCredentialMappings;
use trogon_provider_gateway::provider_connection::management::{
    ProviderConnectionManagement, ProviderConnectionManagementError,
};
use trogon_provider_gateway::provider_connection::validation::ProviderValidationReceipts;
use trogon_std::env::SystemEnv;
use trogonai_proto::model_access::provider_connections::{state::v1alpha1 as state_v1, v1alpha1};

use crate::cli::ProviderConnectionOperation;
use crate::model_request::{
    ModelRequestError, NATS_TIMEOUT, Route, Settings, configured_responses_uri, connect_operator,
};

const MAX_REGISTRATION_BYTES: u64 = 512 * 1024;

#[derive(Debug, thiserror::Error)]
pub(crate) enum ProviderConnectionCliError {
    #[error(transparent)]
    Settings(#[from] ModelRequestError),
    #[error("the command ID must be a non-nil UUID")]
    InvalidCommandId,
    #[error("could not read the provider connection registration")]
    ReadRegistration(#[source] std::io::Error),
    #[error("the provider connection registration exceeds the size limit")]
    RegistrationTooLarge,
    #[error("the registration is not a valid RegisterProviderConnection protobuf")]
    InvalidRegistration,
    #[error("the registration does not match the configured connection")]
    ConnectionMismatch,
    #[error("the registration does not match the approved custody mapping")]
    CredentialMappingDenied,
    #[error("provider connection validation receipt is unavailable or does not match the pending connection")]
    ValidationDenied,
    #[error("the connection revision changed before activation")]
    RevisionChanged,
    #[error("the provider connection operation did not finish within its deadline")]
    Timeout,
    #[error(transparent)]
    Management(#[from] ProviderConnectionManagementError),
    #[error("could not encode the provider connection result")]
    EncodeResult(#[source] serde_json::Error),
    #[error("could not write the provider connection result")]
    WriteResult(#[source] std::io::Error),
}

#[derive(Serialize)]
struct CommandResult {
    // A JetStream position is opaque. Keep exact values when parsed by JSON clients.
    revision: Option<String>,
    lifecycle: &'static str,
}

impl CommandResult {
    fn new(revision: Option<StreamPosition>, lifecycle: &'static str) -> Self {
        Self {
            revision: revision.map(|revision| revision.as_u64().to_string()),
            lifecycle,
        }
    }
}

pub(crate) async fn run(path: &Path, operation: ProviderConnectionOperation) -> Result<(), ProviderConnectionCliError> {
    let settings = Settings::read(path)?;
    let (route, mappings, _) = settings.authority()?;
    let nats = NatsConfig::from_env(&SystemEnv);
    let jetstream = async_nats::jetstream::new(connect_operator(&nats).await?);
    let result = tokio::time::timeout(NATS_TIMEOUT, async {
        let management = ProviderConnectionManagement::open(
            jetstream.clone(),
            &settings.history_stream,
            &settings.history_subject_prefix,
        )
        .await?;
        execute(operation, &route, &mappings, &jetstream, &management).await
    })
    .await
    .map_err(|_| ProviderConnectionCliError::Timeout)??;
    let mut bytes = serde_json::to_vec(&result).map_err(ProviderConnectionCliError::EncodeResult)?;
    bytes.push(b'\n');
    let mut output = tokio::io::stdout();
    output
        .write_all(&bytes)
        .await
        .map_err(ProviderConnectionCliError::WriteResult)?;
    output.flush().await.map_err(ProviderConnectionCliError::WriteResult)
}

async fn execute(
    operation: ProviderConnectionOperation,
    route: &Route,
    mappings: &ModelCredentialMappings,
    jetstream: &async_nats::jetstream::Context,
    management: &ProviderConnectionManagement,
) -> Result<CommandResult, ProviderConnectionCliError> {
    match operation {
        ProviderConnectionOperation::Register {
            registration,
            command_id,
        } => {
            let command = read_registration(&registration)?;
            let command_id = non_nil(command_id)?;
            check_registration(&command, route, mappings)?;
            let revision = management.register(&route.tenant, command_id, command).await?;
            Ok(CommandResult::new(Some(revision), "pending"))
        }
        ProviderConnectionOperation::Show => {
            let snapshot = management.read(&route.tenant, &route.connection_id).await?;
            let lifecycle = match snapshot.state.state.as_ref() {
                Some(state_v1::state::State::Present(connection)) => match connection.lifecycle.as_known() {
                    Some(v1alpha1::ProviderConnectionLifecycle::Pending) => "pending",
                    Some(v1alpha1::ProviderConnectionLifecycle::Active) => "active",
                    Some(v1alpha1::ProviderConnectionLifecycle::Revoked) => "revoked",
                    _ => "unknown",
                },
                _ => "missing",
            };
            Ok(CommandResult::new(snapshot.revision, lifecycle))
        }
        ProviderConnectionOperation::Activate {
            validation_id,
            expected_revision,
            command_id,
        } => {
            let command_id = non_nil(command_id)?;
            let expected_revision = StreamPosition::new(expected_revision);
            let validation_id =
                ProviderValidationId::parse(validation_id).map_err(|_| ProviderConnectionCliError::ValidationDenied)?;
            if let Some(revision) = management
                .recover_activation(
                    &route.tenant,
                    &route.connection_id,
                    command_id,
                    expected_revision,
                    &validation_id,
                )
                .await?
            {
                return Ok(CommandResult::new(Some(revision), "active"));
            }
            let snapshot = management.read(&route.tenant, &route.connection_id).await?;
            if snapshot.revision != Some(expected_revision) {
                return Err(ProviderConnectionCliError::RevisionChanged);
            }
            check_pending_route(&snapshot.state, route, mappings)?;
            let receipts = ProviderValidationReceipts::open(jetstream)
                .await
                .map_err(|_| ProviderConnectionCliError::ValidationDenied)?;
            let validation = receipts
                .verify(&route.tenant, &snapshot.state, expected_revision, &validation_id)
                .await
                .map_err(|_| ProviderConnectionCliError::ValidationDenied)?;
            let expires_at = validation.expires_at();
            let command = ActivateProviderConnection::from_trusted_validation(
                route.connection_id.clone(),
                validation.into_validation(),
            );
            let revision = management
                .activate(&route.tenant, command_id, expected_revision, expires_at, command)
                .await?;
            Ok(CommandResult::new(Some(revision), "active"))
        }
        ProviderConnectionOperation::Revoke {
            expected_revision,
            command_id,
        } => {
            let command_id = non_nil(command_id)?;
            let command = RevokeProviderConnection::new(route.connection_id.clone());
            let revision = management
                .revoke(
                    &route.tenant,
                    command_id,
                    StreamPosition::new(expected_revision),
                    command,
                )
                .await?;
            Ok(CommandResult::new(Some(revision), "revoked"))
        }
    }
}

fn check_registration(
    command: &RegisterProviderConnection,
    route: &Route,
    mappings: &ModelCredentialMappings,
) -> Result<(), ProviderConnectionCliError> {
    if command.stream_id() != &route.connection_id {
        return Err(ProviderConnectionCliError::ConnectionMismatch);
    }
    let (pending, _) = evaluate_decision(ProviderConnectionState::default(), command)
        .map_err(|_| ProviderConnectionCliError::InvalidRegistration)?;
    check_pending_route(&pending, route, mappings)
}

fn check_pending_route(
    pending: &ProviderConnectionState,
    route: &Route,
    mappings: &ModelCredentialMappings,
) -> Result<(), ProviderConnectionCliError> {
    let uri = configured_responses_uri(pending, &route.model)?;
    mappings
        .verify_pending_binding(&route.binding, pending, &uri)
        .map_err(|_| ProviderConnectionCliError::CredentialMappingDenied)
}

fn read_registration(path: &Path) -> Result<RegisterProviderConnection, ProviderConnectionCliError> {
    let file = File::open(path).map_err(ProviderConnectionCliError::ReadRegistration)?;
    let mut bytes = Vec::new();
    file.take(MAX_REGISTRATION_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(ProviderConnectionCliError::ReadRegistration)?;
    if bytes.len() as u64 > MAX_REGISTRATION_BYTES {
        return Err(ProviderConnectionCliError::RegistrationTooLarge);
    }
    let command = v1alpha1::RegisterProviderConnection::decode_from_slice(&bytes)
        .map_err(|_| ProviderConnectionCliError::InvalidRegistration)?;
    RegisterProviderConnection::try_from(command).map_err(|_| ProviderConnectionCliError::InvalidRegistration)
}

fn non_nil(command_id: CommandId) -> Result<CommandId, ProviderConnectionCliError> {
    if command_id.as_uuid().is_nil() {
        return Err(ProviderConnectionCliError::InvalidCommandId);
    }
    Ok(command_id)
}
