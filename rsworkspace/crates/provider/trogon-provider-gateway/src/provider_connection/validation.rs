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
use serde::Deserialize;
use trogon_decider::evaluate_decision;
use trogon_decider_nats::{ProtectedHistoryError, require_protected_history};
use trogon_decider_runtime::StreamPosition;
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

pub const PROVIDER_VALIDATION_STREAM: &str = "PROVIDER_CONNECTION_VALIDATIONS";
pub const PROVIDER_VALIDATION_SUBJECTS: &str = "model-access.validation.receipts.*.*";
const SUBJECT_PREFIX: &str = "model-access.validation.receipts";

#[derive(Clone, Debug)]
pub struct ProviderValidationReceipts {
    stream: Stream,
}

/// Receipt evidence and its last permissible dispatch time.
#[derive(Debug)]
pub struct VerifiedValidationReceipt {
    validation: VerifiedProviderValidation,
    expires_at: SystemTime,
}

impl VerifiedValidationReceipt {
    pub const fn expires_at(&self) -> SystemTime {
        self.expires_at
    }

    pub fn into_validation(self) -> VerifiedProviderValidation {
        self.validation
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
    #[error("the provider validation receipt does not match the pending connection")]
    Mismatch,
}

impl ProviderValidationReceipts {
    pub async fn open(context: &Context) -> Result<Self, ProviderValidationReceiptError> {
        let stream = context
            .get_stream(PROVIDER_VALIDATION_STREAM)
            .await
            .map_err(ProviderValidationReceiptError::Open)?;
        validate_stream(&stream.cached_info().config)?;
        Ok(Self { stream })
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
        let subject = receipt_subject(tenant, validation_id)?;
        validate_stream(
            &self
                .stream
                .get_info()
                .await
                .map_err(ProviderValidationReceiptError::Inspect)?
                .config,
        )?;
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

        verify_record(
            &message.payload,
            tenant,
            state,
            revision,
            validation_id,
            SystemTime::now(),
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

#[derive(Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(rename_all = "snake_case")]
enum ValidationKind {
    OpenaiResponsesBearerActivationV1,
}

#[derive(Deserialize, PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(rename_all = "snake_case", tag = "kind", deny_unknown_fields)]
enum SubjectEvidence {
    Fingerprint { value: String },
    Unavailable,
}

// The validator attests the upstream observation and its catalog mapping.
// Absence of a provider subject requires an explicit unavailable observation.
#[derive(Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct ReceiptRecord {
    kind: ValidationKind,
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
    issued_at: u64,
    expires_at: u64,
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

    if hex::encode(Sha256Digest::of(bytes).as_bytes()) != id.as_str() {
        return Err(Error::Integrity);
    }
    let record: ReceiptRecord = serde_json::from_slice(bytes).map_err(|_| Error::Malformed)?;
    if record.tenant != tenant.as_str() || record.revision != revision.as_u64() {
        return Err(Error::Mismatch);
    }
    let now = now.duration_since(UNIX_EPOCH).map_err(|_| Error::Expired)?.as_secs();
    if record.issued_at == 0 || record.issued_at > now || now >= record.expires_at {
        return Err(Error::Expired);
    }
    let expires_at = UNIX_EPOCH
        .checked_add(Duration::from_secs(record.expires_at))
        .ok_or(Error::Malformed)?;
    let ValidationKind::OpenaiResponsesBearerActivationV1 = record.kind;
    verify_responses_route(state, &record).ok_or(Error::Mismatch)?;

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
        expires_at,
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

fn verify_responses_route(state: &ProviderConnectionState, record: &ReceiptRecord) -> Option<()> {
    let state_v1::state::State::Present(connection) = state.state.as_ref()? else {
        return None;
    };
    let configuration = connection.configuration.as_option()?;
    let [protocol] = configuration.supported_protocols.as_slice() else {
        return None;
    };
    let [offering] = configuration.allowed_models.as_slice() else {
        return None;
    };
    let v1alpha1::provider_endpoint::Endpoint::Network(endpoint) =
        configuration.endpoint.as_option()?.endpoint.as_ref()?
    else {
        return None;
    };
    let pending_binding = connection
        .bindings
        .iter()
        .find(|binding| binding.lifecycle.as_known() == Some(v1alpha1::CredentialBindingLifecycle::Pending))?;
    let v1alpha1::credential_binding_configuration::Authentication::StoredApiKey(authentication) = pending_binding
        .binding
        .as_option()?
        .configuration
        .as_option()?
        .authentication
        .as_ref()?
    else {
        return None;
    };
    let catalog_pin = offering.catalog_pin.as_option()?;
    let version = catalog_pin.version_ref.as_option()?;
    let catalog_digest = Sha256Digest::from_digest(catalog_pin.definition_digest.as_option()?).ok()?;

    (configuration.access_scope.as_known() == Some(v1alpha1::ProviderAccessScope::Managed)
        && protocol.as_known() == Some(v1alpha1::ProviderProtocol::OpenaiResponses)
        && authentication.authorization.as_known() == Some(v1alpha1::AuthorizationScheme::BearerToken)
        && endpoint.base_url == record.base_url
        && offering.identifier.as_option()?.value == record.served_model
        && offering.provider_revision == record.provider_revision
        && version.model_id == record.catalog_model_id
        && version.version == record.catalog_version
        && catalog_digest == parse_sha256(&record.catalog_definition_sha256).ok()?)
    .then_some(())
}

#[cfg(test)]
pub(in crate::provider_connection) mod tests;
