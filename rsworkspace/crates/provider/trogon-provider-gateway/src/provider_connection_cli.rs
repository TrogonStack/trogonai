//! Operator-scoped lifecycle management for the model request route.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use buffa::Message;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use trogon_credential_domain::RuntimeServiceId;
use trogon_decider_runtime::{CommandId, StreamPosition};
use trogon_model_access::provider_connection::commands::domain::ProviderValidationId;
use trogon_model_access::provider_connection::commands::{
    ActivateProviderConnection, RegisterProviderConnection, RevokeProviderConnection,
};
use trogon_model_access::provider_connection::credential_release::ModelCredentialValidation;
use trogon_model_access::provider_connection::custody_inventory::{CustodyEntry, ProviderCustodyInventory};
use trogon_model_access::provider_connection::management::{
    ProviderConnectionManagement, ProviderConnectionManagementError,
};
use trogon_model_access::provider_connection::validation::ProviderValidationReceipts;
use trogon_model_access::provider_connection::validator::{ApprovedModel, Endpoint, OpenAiResponsesValidator};
use trogon_nats::NatsConfig;
use trogon_secrets_client::{ReleaseClient, ReleaseClientConfig, RuntimeService, TenantAccount};
use trogon_std::env::SystemEnv;
use trogon_std::time::SystemClock;
use trogonai_proto::model_access::provider_connections::{state::v1alpha1 as state_v1, v1alpha1};

use crate::cli::ProviderConnectionOperation;
use crate::constants::{MAX_CONTROL_RECORD_BYTES, MAX_REGISTRATION_BYTES, NATS_TIMEOUT, VALIDATOR_TIMEOUT};
use crate::model_request::{CredentialSource, ModelRequestError, Route, Settings, digest};
use trogon_provider_gateway::operator::{OperatorError, connect_operator};

#[derive(Debug, thiserror::Error)]
pub(crate) enum ProviderConnectionCliError {
    #[error(transparent)]
    Settings(#[from] ModelRequestError),
    #[error(transparent)]
    Operator(#[from] OperatorError),
    #[error("the command ID must be a non-nil UUID")]
    InvalidCommandId,
    #[error("could not read the provider connection registration")]
    ReadRegistration(#[source] std::io::Error),
    #[error("the provider connection registration exceeds the size limit")]
    RegistrationTooLarge,
    #[error("the registration is not a valid RegisterProviderConnection protobuf")]
    InvalidRegistration,
    #[error(transparent)]
    Pending(#[from] crate::model_request::PendingRouteError),
    #[error("the registration does not match the approved custody mapping")]
    CredentialMappingDenied,
    #[error("could not read or validate the scoped operator record")]
    InvalidControlRecord,
    #[error("could not confirm publication in the provider credential custody inventory")]
    CustodyPublication,
    #[error("could not export the scoped provider credential metadata")]
    CustodyExport,
    #[error("the provider validation probe did not produce a receipt")]
    ProbeDenied,
    #[error("provider connection validation receipt is unavailable or does not match the pending connection")]
    ValidationDenied,
    #[error("the connection revision changed before activation")]
    RevisionChanged,
    #[error("the provider connection operation did not finish within its deadline")]
    Timeout,
    #[error(transparent)]
    Management(#[from] ProviderConnectionManagementError),
    #[error("could not encode the provider operation result")]
    EncodeResult(#[source] serde_json::Error),
    #[error("could not write the provider operation result")]
    WriteResult(#[source] std::io::Error),
}

#[derive(Serialize)]
struct CommandResult {
    // A JetStream position is opaque. Keep exact values when parsed by JSON clients.
    revision: Option<String>,
    lifecycle: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    validation_id: Option<String>,
}

impl CommandResult {
    fn new(revision: Option<StreamPosition>, lifecycle: &'static str) -> Self {
        Self {
            revision: revision.map(|revision| revision.as_u64().to_string()),
            lifecycle,
            validation_id: None,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ValidatorSettings {
    runtime_service: String,
    #[serde(default)]
    endpoint: Endpoint,
    served_model: String,
    catalog_model_id: String,
    catalog_version: String,
    catalog_definition_sha256: String,
}

pub(crate) async fn publish_credential(path: &Path) -> Result<(), ProviderConnectionCliError> {
    let entry: CustodyEntry = read_control_record(path)?;
    let nats = NatsConfig::from_env(&SystemEnv);
    let jetstream = async_nats::jetstream::new(connect_operator(&nats).await?);
    let metadata = tokio::time::timeout(NATS_TIMEOUT, async {
        ProviderCustodyInventory::open(&jetstream).await?.publish(entry).await
    })
    .await
    .map_err(|_| ProviderConnectionCliError::Timeout)?
    .map_err(|_| ProviderConnectionCliError::CustodyPublication)?;
    write_result(&metadata).await
}

pub(crate) async fn export_credential(tenant: &str, reference: &str) -> Result<(), ProviderConnectionCliError> {
    let tenant = TenantAccount::parse(tenant).map_err(|_| ProviderConnectionCliError::CustodyExport)?;
    let nats = NatsConfig::from_env(&SystemEnv);
    let jetstream = async_nats::jetstream::new(connect_operator(&nats).await?);
    let metadata = tokio::time::timeout(NATS_TIMEOUT, async {
        ProviderCustodyInventory::open(&jetstream)
            .await?
            .export_metadata(&tenant, reference)
            .await
    })
    .await
    .map_err(|_| ProviderConnectionCliError::Timeout)?
    .map_err(|_| ProviderConnectionCliError::CustodyExport)?;
    write_result(&metadata).await
}

fn read_control_record<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, ProviderConnectionCliError> {
    let invalid = ProviderConnectionCliError::InvalidControlRecord;
    let file = File::open(path).map_err(|_| ProviderConnectionCliError::InvalidControlRecord)?;
    let mut bytes = Vec::new();
    file.take(MAX_CONTROL_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ProviderConnectionCliError::InvalidControlRecord)?;
    if bytes.len() as u64 > MAX_CONTROL_RECORD_BYTES {
        return Err(invalid);
    }
    serde_json::from_slice(&bytes).map_err(|_| invalid)
}

pub(crate) async fn run(path: &Path, operation: ProviderConnectionOperation) -> Result<(), ProviderConnectionCliError> {
    let settings = Settings::read(path)?;
    let (route, credentials, release_config) = settings.authority()?;
    let nats = NatsConfig::from_env(&SystemEnv);
    let client = connect_operator(&nats).await?;
    let jetstream = async_nats::jetstream::new(client.clone());
    let operation_timeout = if matches!(&operation, ProviderConnectionOperation::Validate { .. }) {
        VALIDATOR_TIMEOUT
    } else {
        NATS_TIMEOUT
    };
    let result = tokio::time::timeout(operation_timeout, async {
        let management = ProviderConnectionManagement::open(
            jetstream.clone(),
            &settings.history_stream,
            &settings.history_subject_prefix,
        )
        .await?;
        match operation {
            ProviderConnectionOperation::Validate { validator_settings } => {
                validate(
                    &validator_settings,
                    &route,
                    credentials,
                    &jetstream,
                    management,
                    client,
                    &release_config,
                )
                .await
            }
            operation => execute(operation, &route, credentials, &jetstream, &management).await,
        }
    })
    .await
    .map_err(|_| ProviderConnectionCliError::Timeout)??;
    write_result(&result).await
}

async fn write_result(result: &impl Serialize) -> Result<(), ProviderConnectionCliError> {
    let mut bytes = serde_json::to_vec(result).map_err(ProviderConnectionCliError::EncodeResult)?;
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
    credentials: CredentialSource,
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
            let pending = route.preview_registration(&command)?;
            let mappings = credentials.resolve(jetstream, route, &pending).await?;
            route.check_pending(&pending, &mappings)?;
            let revision = management.register(&route.tenant, command_id, command).await?;
            Ok(CommandResult::new(Some(revision), "pending"))
        }
        ProviderConnectionOperation::Validate { .. } => Err(ProviderConnectionCliError::InvalidControlRecord),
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
            let requires_pin = credentials.requires_pin();
            let mappings = credentials.resolve(jetstream, route, &snapshot.state).await?;
            route.check_pending(&snapshot.state, &mappings)?;
            let receipts = ProviderValidationReceipts::open(jetstream)
                .await
                .map_err(|_| ProviderConnectionCliError::ValidationDenied)?;
            let validation = receipts
                .verify(&route.tenant, &snapshot.state, expected_revision, &validation_id)
                .await
                .map_err(|_| ProviderConnectionCliError::ValidationDenied)?;
            match validation.credential_pin() {
                Some(pin) if mappings.matches_credential(&route.binding, pin.credential_digest()) => {}
                None if !requires_pin => {}
                _ => return Err(ProviderConnectionCliError::ValidationDenied),
            }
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

async fn validate(
    settings_path: &Path,
    route: &Route,
    credentials: CredentialSource,
    jetstream: &async_nats::jetstream::Context,
    management: ProviderConnectionManagement,
    client: async_nats::Client,
    release_config: &ReleaseClientConfig,
) -> Result<CommandResult, ProviderConnectionCliError> {
    let settings: ValidatorSettings = read_control_record(settings_path)?;
    if settings.served_model != route.model {
        return Err(ProviderConnectionCliError::InvalidControlRecord);
    }
    let runtime_id = RuntimeServiceId::new(&settings.runtime_service)
        .map_err(|_| ProviderConnectionCliError::InvalidControlRecord)?;
    let validator_runtime =
        RuntimeService::new(&runtime_id).map_err(|_| ProviderConnectionCliError::InvalidControlRecord)?;
    let catalog_digest = digest(&settings.catalog_definition_sha256, "catalog_definition_sha256")?;
    let approved_model = match settings.endpoint {
        Endpoint::OpenAi => ApprovedModel::new(
            settings.served_model,
            settings.catalog_model_id,
            settings.catalog_version,
            catalog_digest,
        ),
        Endpoint::OpenAiChatCompletions => ApprovedModel::openai_chat(
            settings.served_model,
            settings.catalog_model_id,
            settings.catalog_version,
            catalog_digest,
            trogon_model_access::provider_connection::chat_completions::OutputLimitField::MaxCompletionTokens,
        ),
        Endpoint::BedrockEast => ApprovedModel::bedrock(
            "us-east-1",
            settings.served_model,
            settings.catalog_model_id,
            settings.catalog_version,
            catalog_digest,
        ),
        Endpoint::BedrockEastInvokeModel => ApprovedModel::bedrock_invoke_model(
            "us-east-1",
            settings.served_model,
            settings.catalog_model_id,
            settings.catalog_version,
            catalog_digest,
        ),
        Endpoint::AnthropicMessages => ApprovedModel::anthropic(
            settings.served_model,
            settings.catalog_model_id,
            settings.catalog_version,
            catalog_digest,
        ),
        Endpoint::GoogleGemini => ApprovedModel::google_gemini(
            settings.served_model,
            settings.catalog_model_id,
            settings.catalog_version,
            catalog_digest,
        ),
        Endpoint::GoogleVertex => ApprovedModel::google_vertex(
            settings.served_model,
            settings.catalog_model_id,
            settings.catalog_version,
            catalog_digest,
        ),
    }
    .map_err(|_| ProviderConnectionCliError::InvalidControlRecord)?;
    let snapshot = management.read(&route.tenant, &route.connection_id).await?;
    let mappings = credentials.resolve(jetstream, route, &snapshot.state).await?;
    route.check_pending(&snapshot.state, &mappings)?;
    let release = ReleaseClient::new(
        client,
        SystemClock,
        ReleaseClientConfig::new(validator_runtime, release_config.service_xkey().clone()),
    );
    let validator = ModelCredentialValidation::new(mappings, release, release_config.runtime_service())
        .map_err(|_| ProviderConnectionCliError::CredentialMappingDenied)?;
    let receipts = ProviderValidationReceipts::open(jetstream)
        .await
        .map_err(|_| ProviderConnectionCliError::ValidationDenied)?;
    let issuer = OpenAiResponsesValidator::new(management, receipts, validator, approved_model);
    let validation_id = issuer
        .validate(&route.binding)
        .await
        .map_err(|_| ProviderConnectionCliError::ProbeDenied)?;
    let mut result = CommandResult::new(snapshot.revision, "pending");
    result.validation_id = Some(validation_id.to_string());
    Ok(result)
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
