//! Reads activation receipts from a protected, independently written stream.
//!
//! Give the validator write access to the receipt subjects and give the
//! activation caller read access only. Store one immutable receipt per subject,
//! using the SHA-256 of its exact JSON bytes as the final subject token.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_nats::jetstream::{
    Context,
    context::GetStreamError,
    stream::{Config, InfoError, LastRawMessageError, LastRawMessageErrorKind, Stream},
};
use serde::{Deserialize, Serialize};
use trogon_credential_domain::CredentialVersion;
use trogon_decider::evaluate_decision;
use trogon_decider_nats::{ProtectedHistoryError, require_protected_history};
use trogon_decider_runtime::{CommandId, StreamPosition};
use trogon_secrets_client::TenantAccount;
use trogonai_proto::{
    agents::agents::v1alpha1::Digest,
    model_access::provider_connections::{state::v1alpha1 as state_v1, v1alpha1},
};

use super::commands::{
    ActivateProviderConnection, ProviderConnectionState,
    domain::{
        CredentialBindingId, ProviderConnectionId, ProviderSubject, ProviderValidationEvidence, ProviderValidationId,
        Sha256Digest, TrustedProviderValidationReceipt, VerifiedProviderValidation,
    },
};
use super::{anthropic, chat_completions, google};

mod constants;
pub mod issuer;
pub mod session;

use constants::SUBJECT_PREFIX;
pub use constants::{PROVIDER_VALIDATION_STREAM, PROVIDER_VALIDATION_SUBJECTS};

#[derive(Clone, Debug)]
pub struct ProviderValidationReceipts {
    stream: Stream,
    context: Context,
}

/// Receipt evidence and its last permissible dispatch time.
#[derive(Debug)]
pub struct VerifiedValidationReceipt {
    validation: VerifiedProviderValidation,
    command_id: Option<CommandId>,
    expires_at: SystemTime,
    credential_pin: Option<ValidatedCredentialPin>,
}

impl VerifiedValidationReceipt {
    /// Signed-in validation command, absent on operator and legacy receipts.
    pub const fn command_id(&self) -> Option<CommandId> {
        self.command_id
    }

    pub const fn expires_at(&self) -> SystemTime {
        self.expires_at
    }

    pub const fn credential_pin(&self) -> Option<&ValidatedCredentialPin> {
        self.credential_pin.as_ref()
    }

    pub fn into_validation(self) -> VerifiedProviderValidation {
        self.validation
    }
}

/// Exact custody credential checked by the provider during validation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedCredentialPin {
    version: CredentialVersion,
    credential_digest: Sha256Digest,
}

impl ValidatedCredentialPin {
    pub const fn version(&self) -> CredentialVersion {
        self.version
    }

    pub const fn credential_digest(&self) -> &Sha256Digest {
        &self.credential_digest
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderValidationReceiptError {
    #[error("could not open the provider validation receipt stream")]
    Open(#[source] GetStreamError),
    #[error("could not inspect the provider validation receipt stream")]
    Inspect(#[source] InfoError),
    #[error("the provider validation receipt stream does not preserve its records")]
    Protection(#[from] ProtectedHistoryError),
    #[error("the provider validation receipt stream has an unexpected topology")]
    Topology,
    #[error("the provider validation receipt identifier is invalid")]
    InvalidId,
    #[error("the provider validation receipt was not found")]
    NotFound,
    #[error("could not read the provider validation receipt")]
    Read(#[source] LastRawMessageError),
    #[error("the provider validation receipt does not match its content address")]
    Integrity,
    #[error("the provider validation receipt has an invalid format")]
    Malformed,
    #[error("the provider validation receipt is outside its validity window")]
    Expired,
    #[error("the provider validation receipt does not match the connection")]
    Mismatch,
}

impl ProviderValidationReceipts {
    pub async fn open(context: &Context) -> Result<Self, ProviderValidationReceiptError> {
        let stream = context
            .get_stream(PROVIDER_VALIDATION_STREAM)
            .await
            .map_err(ProviderValidationReceiptError::Open)?;
        validate_stream(&stream.cached_info().config)?;
        Ok(Self {
            stream,
            context: context.clone(),
        })
    }

    /// Verifies evidence for an authenticated tenant and an authoritative
    /// pending snapshot. Dispatch must guard its append with the same revision.
    pub async fn verify(
        &self,
        tenant: &TenantAccount,
        state: &ProviderConnectionState,
        revision: StreamPosition,
        validation_id: &ProviderValidationId,
    ) -> Result<VerifiedValidationReceipt, ProviderValidationReceiptError> {
        let data = self.load_receipt(tenant, validation_id).await?;
        verify_record(&data, tenant, state, revision, validation_id, SystemTime::now())
    }

    /// Reads the credential pin after admission from the receipt in the committed activation.
    /// The caller must obtain that reference from protected connection history.
    /// Its dispatch expiry applies to activation, which has already been committed.
    /// A legacy receipt can prove prior activation without attesting a credential version.
    pub async fn active_credential_pin(
        &self,
        tenant: &TenantAccount,
        state: &ProviderConnectionState,
        validation_id: &ProviderValidationId,
    ) -> Result<Option<ValidatedCredentialPin>, ProviderValidationReceiptError> {
        let data = self.load_receipt(tenant, validation_id).await?;
        verify_active_record(&data, tenant, state, validation_id)
    }

    async fn load_receipt(
        &self,
        tenant: &TenantAccount,
        validation_id: &ProviderValidationId,
    ) -> Result<axum::body::Bytes, ProviderValidationReceiptError> {
        let subject = receipt_subject(tenant, validation_id)?;
        self.check_stream().await?;
        let message = self
            .stream
            .get_last_raw_message_by_subject(&subject)
            .await
            .map_err(|error| match error.kind() {
                LastRawMessageErrorKind::NoMessageFound => ProviderValidationReceiptError::NotFound,
                _ => ProviderValidationReceiptError::Read(error),
            })?;
        if message.subject.as_str() != subject {
            return Err(ProviderValidationReceiptError::Integrity);
        }
        Ok(message.payload)
    }

    async fn check_stream(&self) -> Result<(), ProviderValidationReceiptError> {
        validate_stream(
            &self
                .stream
                .get_info()
                .await
                .map_err(ProviderValidationReceiptError::Inspect)?
                .config,
        )
    }
}

fn validate_stream(config: &Config) -> Result<(), ProviderValidationReceiptError> {
    require_protected_history(config)?;
    if config.name != PROVIDER_VALIDATION_STREAM
        || config.subjects != [PROVIDER_VALIDATION_SUBJECTS]
        || config.mirror.is_some()
        || config.sources.as_ref().is_some_and(|sources| !sources.is_empty())
        || config.republish.is_some()
    {
        return Err(ProviderValidationReceiptError::Topology);
    }
    Ok(())
}

fn receipt_subject(
    tenant: &TenantAccount,
    validation_id: &ProviderValidationId,
) -> Result<String, ProviderValidationReceiptError> {
    let id = validation_id.as_str();
    if id.len() != 64 || !id.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(ProviderValidationReceiptError::InvalidId);
    }
    Ok(format!("{SUBJECT_PREFIX}.{tenant}.{id}"))
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ValidationKind {
    OpenaiResponsesBearerActivationV1,
    OpenaiResponsesBearerActivationV2,
    OpenaiResponsesBearerActivationV3,
    /// Read compatibility only: carries no credential pin and is never issued.
    OpenaiChatCompletionsBearerActivationV1,
    OpenaiChatCompletionsBearerActivationV2,
    OpenaiChatCompletionsBearerActivationV3,
    BedrockConverseBearerActivationV1,
    BedrockConverseBearerActivationV2,
    BedrockInvokeModelBearerActivationV1,
    BedrockInvokeModelBearerActivationV2,
    AnthropicMessagesXApiKeyActivationV2,
    AnthropicMessagesXApiKeyActivationV3,
    GeminiGenerateContentXGoogApiKeyActivationV2,
    GeminiGenerateContentXGoogApiKeyActivationV3,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "kind", deny_unknown_fields)]
enum SubjectEvidence {
    Fingerprint { value: String },
    Unavailable,
}

// The validator attests the upstream observation and its catalog mapping.
// Absence of a provider subject requires an explicit unavailable observation.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReceiptRecord {
    kind: ValidationKind,
    #[serde(
        default,
        deserialize_with = "receipt_command",
        skip_serializing_if = "Option::is_none"
    )]
    command_id: Option<CommandId>,
    tenant: String,
    revision: u64,
    connection_id: String,
    binding_id: String,
    configuration_sha256: String,
    binding_configuration_sha256: String,
    base_url: String,
    served_model: String,
    provider_revision: Option<String>,
    catalog_model_id: String,
    catalog_version: String,
    catalog_definition_sha256: String,
    provider_subject: SubjectEvidence,
    #[serde(skip_serializing_if = "Option::is_none")]
    credential_pin: Option<CredentialPinRecord>,
    issued_at: u64,
    expires_at: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CredentialPinRecord {
    version: u64,
    credential_sha256: String,
}

impl ReceiptRecord {
    fn validated_pin(&self) -> Result<Option<ValidatedCredentialPin>, ProviderValidationReceiptError> {
        type Error = ProviderValidationReceiptError;
        match (&self.kind, &self.credential_pin) {
            (ValidationKind::OpenaiResponsesBearerActivationV1, None) => Ok(None),
            (ValidationKind::OpenaiChatCompletionsBearerActivationV1, None) => Ok(None),
            (
                ValidationKind::OpenaiResponsesBearerActivationV2
                | ValidationKind::OpenaiResponsesBearerActivationV3
                | ValidationKind::OpenaiChatCompletionsBearerActivationV2
                | ValidationKind::OpenaiChatCompletionsBearerActivationV3
                | ValidationKind::BedrockConverseBearerActivationV1
                | ValidationKind::BedrockConverseBearerActivationV2
                | ValidationKind::BedrockInvokeModelBearerActivationV1
                | ValidationKind::BedrockInvokeModelBearerActivationV2,
                Some(pin),
            ) => Ok(Some(ValidatedCredentialPin {
                version: CredentialVersion::new(pin.version).map_err(|_| Error::Malformed)?,
                credential_digest: parse_sha256(&pin.credential_sha256)?,
            })),
            (
                ValidationKind::AnthropicMessagesXApiKeyActivationV2
                | ValidationKind::AnthropicMessagesXApiKeyActivationV3,
                Some(pin),
            ) => Ok(Some(ValidatedCredentialPin {
                version: CredentialVersion::new(pin.version).map_err(|_| Error::Malformed)?,
                credential_digest: parse_sha256(&pin.credential_sha256)?,
            })),
            (
                ValidationKind::GeminiGenerateContentXGoogApiKeyActivationV2
                | ValidationKind::GeminiGenerateContentXGoogApiKeyActivationV3,
                Some(pin),
            ) => Ok(Some(ValidatedCredentialPin {
                version: CredentialVersion::new(pin.version).map_err(|_| Error::Malformed)?,
                credential_digest: parse_sha256(&pin.credential_sha256)?,
            })),
            _ => Err(Error::Malformed),
        }
    }
}

fn receipt_command<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<CommandId>, D::Error> {
    let raw = String::deserialize(deserializer)?;
    raw.parse::<CommandId>()
        .ok()
        .filter(|id| !id.as_uuid().is_nil() && id.to_string() == raw)
        .map(Some)
        .ok_or_else(|| serde::de::Error::custom("invalid validation command"))
}

fn receipt_record(
    bytes: &[u8],
    tenant: &TenantAccount,
    id: &ProviderValidationId,
) -> Result<ReceiptRecord, ProviderValidationReceiptError> {
    type Error = ProviderValidationReceiptError;
    if hex::encode(Sha256Digest::of(bytes).as_bytes()) != id.as_str() {
        return Err(Error::Integrity);
    }
    let record: ReceiptRecord = serde_json::from_slice(bytes).map_err(|_| Error::Malformed)?;
    if record.tenant != tenant.as_str() {
        return Err(Error::Mismatch);
    }
    if matches!(
        record.kind,
        ValidationKind::OpenaiResponsesBearerActivationV3
            | ValidationKind::OpenaiChatCompletionsBearerActivationV3
            | ValidationKind::BedrockConverseBearerActivationV2
            | ValidationKind::BedrockInvokeModelBearerActivationV2
            | ValidationKind::AnthropicMessagesXApiKeyActivationV3
            | ValidationKind::GeminiGenerateContentXGoogApiKeyActivationV3
    ) != record.command_id.is_some()
    {
        return Err(Error::Malformed);
    }
    Ok(record)
}

fn verify_active_record(
    bytes: &[u8],
    tenant: &TenantAccount,
    state: &ProviderConnectionState,
    id: &ProviderValidationId,
) -> Result<Option<ValidatedCredentialPin>, ProviderValidationReceiptError> {
    type Error = ProviderValidationReceiptError;
    let record = receipt_record(bytes, tenant, id)?;
    let route = responses_route(state, v1alpha1::ProviderConnectionLifecycle::Active).ok_or(Error::Mismatch)?;
    if !route.matches(&record)
        || route.connection_id != record.connection_id
        || route.binding_id != record.binding_id
        || route.configuration_digest != parse_sha256(&record.configuration_sha256)?
        || route.binding_digest != parse_sha256(&record.binding_configuration_sha256)?
        || route.provider_subject != record.provider_subject
    {
        return Err(Error::Mismatch);
    }
    record.validated_pin()
}

fn verify_record(
    bytes: &[u8],
    tenant: &TenantAccount,
    state: &ProviderConnectionState,
    revision: StreamPosition,
    id: &ProviderValidationId,
    now: SystemTime,
) -> Result<VerifiedValidationReceipt, ProviderValidationReceiptError> {
    type Error = ProviderValidationReceiptError;

    let record = receipt_record(bytes, tenant, id)?;
    if record.revision != revision.as_u64() {
        return Err(Error::Mismatch);
    }
    let now = now.duration_since(UNIX_EPOCH).map_err(|_| Error::Expired)?.as_secs();
    if record.issued_at == 0 || record.issued_at > now || now >= record.expires_at {
        return Err(Error::Expired);
    }
    let expires_at = UNIX_EPOCH
        .checked_add(Duration::from_secs(record.expires_at))
        .ok_or(Error::Malformed)?;
    let route = responses_route(state, v1alpha1::ProviderConnectionLifecycle::Pending).ok_or(Error::Mismatch)?;
    if !route.matches(&record) {
        return Err(Error::Mismatch);
    }
    let credential_pin = record.validated_pin()?;

    let connection_id = ProviderConnectionId::parse(record.connection_id).map_err(|_| Error::Malformed)?;
    let provider_subject = match record.provider_subject {
        SubjectEvidence::Fingerprint { value } => Some(ProviderSubject::parse(value).map_err(|_| Error::Malformed)?),
        SubjectEvidence::Unavailable => None,
    };
    let verified = VerifiedProviderValidation::from_trusted_receipt(TrustedProviderValidationReceipt {
        validation_id: id.as_str().to_owned(),
        evidence: ProviderValidationEvidence {
            connection_id: connection_id.clone(),
            binding_id: CredentialBindingId::parse(record.binding_id).map_err(|_| Error::Malformed)?,
            configuration_digest: parse_sha256(&record.configuration_sha256)?,
            binding_configuration_digest: parse_sha256(&record.binding_configuration_sha256)?,
            provider_subject,
        },
    })
    .map_err(|_| Error::Malformed)?;

    let command = ActivateProviderConnection::from_trusted_validation(connection_id, verified.clone());
    evaluate_decision(state.clone(), &command).map_err(|_| Error::Mismatch)?;
    Ok(VerifiedValidationReceipt {
        validation: verified,
        command_id: record.command_id,
        expires_at,
        credential_pin,
    })
}

fn parse_sha256(value: &str) -> Result<Sha256Digest, ProviderValidationReceiptError> {
    let value = hex::decode(value).map_err(|_| ProviderValidationReceiptError::Malformed)?;
    Sha256Digest::from_digest(&Digest {
        algorithm: "sha256".to_owned(),
        value,
    })
    .map_err(|_| ProviderValidationReceiptError::Malformed)
}

struct ResponsesRoute<'a> {
    connection_id: &'a str,
    binding_id: &'a str,
    configuration_digest: Sha256Digest,
    binding_digest: Sha256Digest,
    provider: &'a str,
    protocol: v1alpha1::ProviderProtocol,
    base_url: &'a str,
    served_model: &'a str,
    provider_revision: Option<&'a str>,
    catalog_model_id: &'a str,
    catalog_version: &'a str,
    catalog_digest: Sha256Digest,
    provider_subject: SubjectEvidence,
    output_limit_field: Option<chat_completions::OutputLimitField>,
}

impl ResponsesRoute<'_> {
    fn matches(&self, record: &ReceiptRecord) -> bool {
        let provider_matches = match record.kind {
            ValidationKind::OpenaiResponsesBearerActivationV1
            | ValidationKind::OpenaiResponsesBearerActivationV2
            | ValidationKind::OpenaiResponsesBearerActivationV3 => {
                self.provider == "openai" && self.protocol == v1alpha1::ProviderProtocol::OpenaiResponses
            }
            ValidationKind::OpenaiChatCompletionsBearerActivationV1
            | ValidationKind::OpenaiChatCompletionsBearerActivationV2
            | ValidationKind::OpenaiChatCompletionsBearerActivationV3 => {
                self.provider == "openai"
                    && self.protocol == v1alpha1::ProviderProtocol::OpenaiChatCompletions
                    && self.output_limit_field.is_some()
            }
            ValidationKind::BedrockConverseBearerActivationV1 | ValidationKind::BedrockConverseBearerActivationV2 => {
                self.provider == "bedrock" && self.protocol == v1alpha1::ProviderProtocol::BedrockConverse
            }
            ValidationKind::BedrockInvokeModelBearerActivationV1
            | ValidationKind::BedrockInvokeModelBearerActivationV2 => {
                self.provider == "bedrock" && self.protocol == v1alpha1::ProviderProtocol::BedrockModelInvoke
            }
            ValidationKind::AnthropicMessagesXApiKeyActivationV2
            | ValidationKind::AnthropicMessagesXApiKeyActivationV3 => {
                self.provider == "anthropic" && self.protocol == v1alpha1::ProviderProtocol::AnthropicMessages
            }
            ValidationKind::GeminiGenerateContentXGoogApiKeyActivationV2
            | ValidationKind::GeminiGenerateContentXGoogApiKeyActivationV3 => {
                self.provider == "google-gemini" && self.protocol == v1alpha1::ProviderProtocol::GeminiGenerateContent
            }
        };
        provider_matches
            && self.base_url == record.base_url
            && self.served_model == record.served_model
            && self.provider_revision == record.provider_revision.as_deref()
            && self.catalog_model_id == record.catalog_model_id
            && self.catalog_version == record.catalog_version
            && parse_sha256(&record.catalog_definition_sha256).is_ok_and(|digest| self.catalog_digest == digest)
    }
}

fn responses_route(
    state: &ProviderConnectionState,
    lifecycle: v1alpha1::ProviderConnectionLifecycle,
) -> Option<ResponsesRoute<'_>> {
    let state_v1::state::State::Present(connection) = state.state.as_ref()? else {
        return None;
    };
    if connection.lifecycle.as_known() != Some(lifecycle) {
        return None;
    }
    let binding_lifecycle = match lifecycle {
        v1alpha1::ProviderConnectionLifecycle::Pending => v1alpha1::CredentialBindingLifecycle::Pending,
        v1alpha1::ProviderConnectionLifecycle::Active => v1alpha1::CredentialBindingLifecycle::Active,
        _ => return None,
    };
    let configuration = connection.configuration.as_option()?;
    let [protocol] = configuration.supported_protocols.as_slice() else {
        return None;
    };
    let provider = configuration.provider.as_option()?.value.as_str();
    let protocol = protocol.as_known()?;
    // Only Chat Completions encodes the field on the wire. Responses connections may carry
    // a selection too, which must not change what they are approved for.
    let output_limit_field = configuration
        .open_ai_output_limit_field
        .as_ref()
        .filter(|_| protocol == v1alpha1::ProviderProtocol::OpenaiChatCompletions)
        .and_then(|field| match field.as_known()? {
            v1alpha1::OpenAiOutputLimitField::MaxTokens => Some(chat_completions::OutputLimitField::MaxTokens),
            v1alpha1::OpenAiOutputLimitField::MaxCompletionTokens => {
                Some(chat_completions::OutputLimitField::MaxCompletionTokens)
            }
            v1alpha1::OpenAiOutputLimitField::InferFromModel | v1alpha1::OpenAiOutputLimitField::Unspecified => None,
        });
    let [offering] = configuration.allowed_models.as_slice() else {
        return None;
    };
    let v1alpha1::provider_endpoint::Endpoint::Network(endpoint) =
        configuration.endpoint.as_option()?.endpoint.as_ref()?
    else {
        return None;
    };
    let binding = connection
        .bindings
        .iter()
        .find(|state| state.lifecycle.as_known() == Some(binding_lifecycle))?
        .binding
        .as_option()?;
    let v1alpha1::credential_binding_configuration::Authentication::StoredApiKey(authentication) =
        binding.configuration.as_option()?.authentication.as_ref()?
    else {
        return None;
    };
    if configuration.access_scope.as_known() != Some(v1alpha1::ProviderAccessScope::Managed)
        || !match (provider, protocol) {
            ("openai", v1alpha1::ProviderProtocol::OpenaiResponses) => true,
            ("openai", v1alpha1::ProviderProtocol::OpenaiChatCompletions) => {
                output_limit_field.is_some() && chat_completions::chat_completions_uri(&endpoint.base_url).is_some()
            }
            ("bedrock", v1alpha1::ProviderProtocol::BedrockConverse) => {
                super::bedrock::converse_uri(&endpoint.base_url, &offering.identifier.as_option()?.value).is_some()
            }
            ("bedrock", v1alpha1::ProviderProtocol::BedrockModelInvoke) => {
                super::bedrock::invoke_model_uri(&endpoint.base_url, &offering.identifier.as_option()?.value).is_some()
            }
            ("anthropic", v1alpha1::ProviderProtocol::AnthropicMessages) => {
                anthropic::messages_uri(&endpoint.base_url, &offering.identifier.as_option()?.value).is_some()
            }
            ("google-gemini", v1alpha1::ProviderProtocol::GeminiGenerateContent) => {
                google::generate_content_uri(&endpoint.base_url, &offering.identifier.as_option()?.value).is_some()
            }
            // These protocol enum values have no approved Google endpoint or
            // credential contract. Keep them out of validation admission even
            // when a caller supplies a plausible-looking URL and model.
            ("google", v1alpha1::ProviderProtocol::GoogleGenerateContent)
            | ("google", v1alpha1::ProviderProtocol::GoogleRawPredict) => false,
            _ => false,
        }
        || !managed_route_supports_scheme(provider, protocol, authentication.authorization.as_known())
    {
        return None;
    }
    let catalog_pin = offering.catalog_pin.as_option()?;
    let version = catalog_pin.version_ref.as_option()?;
    let provider_subject = configuration
        .provider_subject
        .as_option()
        .map_or(SubjectEvidence::Unavailable, |subject| SubjectEvidence::Fingerprint {
            value: subject.value.clone(),
        });

    Some(ResponsesRoute {
        connection_id: &connection.id.as_option()?.value,
        binding_id: &binding.id.as_option()?.value,
        configuration_digest: Sha256Digest::from_digest(connection.configuration_digest.as_option()?).ok()?,
        binding_digest: Sha256Digest::from_digest(binding.configuration_digest.as_option()?).ok()?,
        provider: &configuration.provider.as_option()?.value,
        protocol,
        base_url: &endpoint.base_url,
        served_model: &offering.identifier.as_option()?.value,
        provider_revision: offering.provider_revision.as_deref(),
        catalog_model_id: &version.model_id,
        catalog_version: &version.version,
        catalog_digest: Sha256Digest::from_digest(catalog_pin.definition_digest.as_option()?).ok()?,
        provider_subject,
        output_limit_field,
    })
}

fn managed_route_supports_scheme(
    provider: &str,
    protocol: v1alpha1::ProviderProtocol,
    authorization: Option<v1alpha1::AuthorizationScheme>,
) -> bool {
    match (provider, protocol, authorization) {
        ("openai", v1alpha1::ProviderProtocol::OpenaiResponses, Some(v1alpha1::AuthorizationScheme::BearerToken))
        | (
            "openai",
            v1alpha1::ProviderProtocol::OpenaiChatCompletions,
            Some(v1alpha1::AuthorizationScheme::BearerToken),
        )
        | ("bedrock", v1alpha1::ProviderProtocol::BedrockConverse, Some(v1alpha1::AuthorizationScheme::BearerToken))
        | (
            "bedrock",
            v1alpha1::ProviderProtocol::BedrockModelInvoke,
            Some(v1alpha1::AuthorizationScheme::BearerToken),
        )
        | ("anthropic", v1alpha1::ProviderProtocol::AnthropicMessages, Some(v1alpha1::AuthorizationScheme::XApiKey))
        | (
            "google-gemini",
            v1alpha1::ProviderProtocol::GeminiGenerateContent,
            Some(v1alpha1::AuthorizationScheme::XGoogApiKey),
        ) => true,
        // The separate Google protocol enum values remain refused until an
        // endpoint, model, request/response and credential contract exists.
        _ => false,
    }
}

#[cfg(test)]
pub(in crate::provider_connection) mod tests;
