//! One bounded probe of a pending connection using the validator's custody workload.

use std::future::Future;
use std::time::{SystemTime, UNIX_EPOCH};

use async_nats::jetstream::context::PublishError;
use async_nats::jetstream::message::PublishMessage;
use axum::http::header::{ACCEPT, CONTENT_TYPE};
use axum::http::{Request, StatusCode, Uri};
use serde::{Deserialize, Serialize};
use trogon_credential_domain::AuditCorrelationId;
use trogon_decider_runtime::{CommandId, StreamPosition};
use trogon_nats::{RequestClient, jetstream::JetStreamPublishMessage};
use trogon_std::time::EpochClock;
use uuid::Uuid;

use super::super::bedrock;
use super::super::credential_release::{
    ModelCredentialBinding, ModelCredentialReleaseError, ModelCredentialValidation,
};
use super::super::management::{
    ProviderConnectionManagement, ProviderConnectionManagementError, ProviderConnectionSnapshot,
};
use super::super::transport::{ProviderResponse, ProviderTransport, ProviderTransportError};
use super::constants::{
    MAX_OUTPUT_TOKENS, MAX_RESPONSE_BYTES, OPENAI_BASE_URL, OPENAI_RESPONSES_URI, RECEIPT_LIFETIME, VALIDATION_TIMEOUT,
};
use super::{
    CredentialPinRecord, PROVIDER_VALIDATION_STREAM, ProviderValidationId, ProviderValidationReceiptError,
    ProviderValidationReceipts, ReceiptRecord, ResponsesRoute, Sha256Digest, SubjectEvidence, TenantAccount,
    ValidationKind, receipt_subject, responses_route, v1alpha1,
};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
pub enum Endpoint {
    #[default]
    #[serde(rename = "openai")]
    OpenAi,
    #[serde(rename = "bedrock-us-east-1")]
    BedrockEast,
}

impl Endpoint {
    pub fn provider_id(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::BedrockEast => "bedrock",
        }
    }

    pub fn region(self) -> Option<&'static str> {
        match self {
            Self::OpenAi => None,
            Self::BedrockEast => Some("us-east-1"),
        }
    }

    pub fn base_url(self) -> &'static str {
        match self {
            Self::OpenAi => OPENAI_BASE_URL,
            Self::BedrockEast => bedrock::BASE_URL,
        }
    }
}

/// An exact endpoint, served model and catalog pin from independent validator configuration.
#[derive(Debug)]
pub struct ApprovedModel {
    endpoint: Endpoint,
    served_model: String,
    catalog_model_id: String,
    catalog_version: String,
    catalog_digest: Sha256Digest,
}

/// Compatibility name for existing OpenAI callers.
pub type ApprovedOpenAiModel = ApprovedModel;
pub type OpenAiResponsesValidator<N, C> = ProviderValidator<N, C>;
pub type OpenAiValidationError = ProviderProbeError;

impl ApprovedModel {
    pub fn new(
        served_model: String,
        catalog_model_id: String,
        catalog_version: String,
        catalog_digest: Sha256Digest,
    ) -> Result<Self, ProviderProbeError> {
        if !is_dated_model(&served_model) || catalog_model_id.trim().is_empty() || catalog_version.trim().is_empty() {
            return Err(ProviderProbeError::InvalidApproval);
        }
        Ok(Self {
            endpoint: Endpoint::OpenAi,
            served_model,
            catalog_model_id,
            catalog_version,
            catalog_digest,
        })
    }

    pub fn bedrock(
        region: &str,
        served_model: String,
        catalog_model_id: String,
        catalog_version: String,
        catalog_digest: Sha256Digest,
    ) -> Result<Self, ProviderProbeError> {
        if Endpoint::BedrockEast.region() != Some(region) {
            return Err(ProviderProbeError::InvalidApproval);
        }
        if served_model != bedrock::MODEL || catalog_model_id.trim().is_empty() || catalog_version.trim().is_empty() {
            return Err(ProviderProbeError::InvalidApproval);
        }
        Ok(Self {
            endpoint: Endpoint::BedrockEast,
            served_model,
            catalog_model_id,
            catalog_version,
            catalog_digest,
        })
    }

    pub(super) fn permits(&self, route: &ResponsesRoute<'_>) -> bool {
        route.base_url == self.endpoint.base_url()
            && route.provider == self.endpoint.provider_id()
            && route.served_model == self.served_model
            && route
                .provider_revision
                .is_none_or(|revision| revision == self.served_model)
            && route.catalog_model_id == self.catalog_model_id
            && route.catalog_version == self.catalog_version
            && route.catalog_digest == self.catalog_digest
            && route.provider_subject == SubjectEvidence::Unavailable
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderProbeError {
    #[error("the validator requires an approved catalog pin and an exact provider model")]
    InvalidApproval,
    #[error("the pending connection does not match the independently approved provider route")]
    RouteMismatch,
    #[error("permission to validate the connection was withdrawn")]
    Denied,
    #[error("the pending connection changed during validation")]
    ConnectionChanged,
    #[error("provider validation exceeded its deadline")]
    Timeout,
    #[error("the probe request could not be constructed")]
    Request,
    #[error("the current time cannot be represented in a receipt")]
    Clock,
    #[error("the provider declined the probe")]
    Declined,
    #[error("the probe response does not prove completion with the approved model")]
    Response,
    #[error("the probe response exceeds the validation size limit")]
    ResponseTooLarge,
    #[error("custody did not attest a static credential version")]
    MissingCredentialVersion,
    #[error("provider validation could not read connection history")]
    Management(#[from] ProviderConnectionManagementError),
    #[error("provider validation could not obtain the pending binding credential")]
    Custody(#[from] ModelCredentialReleaseError),
    #[error("provider validation could not complete the probe")]
    Transport(#[from] ProviderTransportError),
    #[error("provider validation could not read the receipt stream")]
    Receipts(#[from] ProviderValidationReceiptError),
    #[error("the provider validation receipt could not be published")]
    Publish(#[source] PublishError),
    #[error("the receipt write was not acknowledged by the configured stream")]
    UnconfirmedPublish,
}

pub struct ProviderValidator<N, C> {
    management: ProviderConnectionManagement,
    receipts: ProviderValidationReceipts,
    credentials: ModelCredentialValidation<N, C>,
    approved: ApprovedModel,
}

impl<N, C> ProviderValidator<N, C>
where
    N: RequestClient,
    N::RequestError: 'static,
    C: EpochClock,
{
    /// Use the validator workload's credentials with read access to the connection
    /// stream, access to custody for validation, and write access to receipt subjects.
    pub fn new(
        management: ProviderConnectionManagement,
        receipts: ProviderValidationReceipts,
        credentials: ModelCredentialValidation<N, C>,
        approved: ApprovedModel,
    ) -> Self {
        Self {
            management,
            receipts,
            credentials,
            approved,
        }
    }

    pub async fn validate(&self, route: &ModelCredentialBinding) -> Result<ProviderValidationId, ProviderProbeError> {
        self.validate_checked(route, |_| std::future::ready(true)).await
    }

    /// Check the expected revision and current grant before release, send and publication.
    pub async fn validate_checked<A: Future<Output = bool>>(
        &self,
        route: &ModelCredentialBinding,
        authorize: impl Fn(StreamPosition) -> A,
    ) -> Result<ProviderValidationId, ProviderProbeError> {
        self.run_probe(route, authorize, None, |_| std::future::ready(true))
            .await
    }

    /// Persist the command's receipt ID before publication. The callback
    /// must acknowledge a durable link before the validator can publish.
    pub async fn validate_linked<A: Future<Output = bool>, L: Future<Output = bool>>(
        &self,
        route: &ModelCredentialBinding,
        command: CommandId,
        authorize: impl Fn(StreamPosition) -> A,
        link: impl FnOnce(ProviderValidationId) -> L,
    ) -> Result<ProviderValidationId, ProviderProbeError> {
        if command.as_uuid().is_nil() {
            return Err(ProviderProbeError::InvalidApproval);
        }
        self.run_probe(route, authorize, Some(command), link).await
    }

    async fn run_probe<A: Future<Output = bool>, L: Future<Output = bool>>(
        &self,
        route: &ModelCredentialBinding,
        authorize: impl Fn(StreamPosition) -> A,
        command: Option<CommandId>,
        link: impl FnOnce(ProviderValidationId) -> L,
    ) -> Result<ProviderValidationId, ProviderProbeError> {
        tokio::time::timeout(
            VALIDATION_TIMEOUT,
            self.probe_and_issue(route, authorize, command, link, |uri| async move {
                ProviderTransport::prepare(&uri, VALIDATION_TIMEOUT).await
            }),
        )
        .await
        .map_err(|_| ProviderProbeError::Timeout)?
    }

    async fn probe_and_issue<F, A: Future<Output = bool>, L: Future<Output = bool>>(
        &self,
        binding: &ModelCredentialBinding,
        authorize: impl Fn(StreamPosition) -> A,
        command: Option<CommandId>,
        link: impl FnOnce(ProviderValidationId) -> L,
        prepare: impl FnOnce(Uri) -> F,
    ) -> Result<ProviderValidationId, ProviderProbeError>
    where
        F: Future<Output = Result<ProviderTransport, ProviderTransportError>>,
    {
        let pending = self.management.read(binding.tenant(), binding.connection_id()).await?;
        let revision = pending.revision.ok_or(ProviderProbeError::RouteMismatch)?;
        let route = responses_route(&pending.state, v1alpha1::ProviderConnectionLifecycle::Pending)
            .filter(|route| {
                self.approved.permits(route)
                    && route.connection_id == binding.connection_id().as_str()
                    && route.binding_id == binding.binding_id().as_str()
            })
            .ok_or(ProviderProbeError::RouteMismatch)?;

        self.receipts.check_stream().await?;
        let converse = route.provider == "bedrock";
        let (uri, request) = if converse {
            let uri = bedrock::converse_uri(route.base_url, route.served_model).ok_or(ProviderProbeError::Request)?;
            let payload = bedrock::request_body("Reply with OK.", MAX_OUTPUT_TOKENS.into())
                .map_err(|_| ProviderProbeError::Request)?;
            let request = json_request(&uri, payload)?;
            (uri, request)
        } else {
            let uri = OPENAI_RESPONSES_URI.parse().map_err(|_| ProviderProbeError::Request)?;
            let request = probe_request(&uri, route.served_model)?;
            (uri, request)
        };
        let transport = prepare(uri.clone()).await?;
        let correlation =
            AuditCorrelationId::new(Uuid::new_v4().to_string()).map_err(|_| ProviderProbeError::Request)?;
        if !authorize(revision).await {
            return Err(ProviderProbeError::Denied);
        }
        let authorized = self
            .credentials
            .authorize_versioned_request(binding, &pending.state, &uri, correlation, request)
            .await?;
        let credential_pin = CredentialPinRecord {
            version: authorized
                .credential_version()
                .ok_or(ProviderProbeError::MissingCredentialVersion)?
                .get(),
            credential_sha256: hex::encode(authorized.credential_digest().as_bytes()),
        };

        self.check_unchanged(binding, &pending).await?;
        if !authorize(revision).await {
            return Err(ProviderProbeError::Denied);
        }
        let response = transport.send(authorized).await?;
        read_probe(response, route.served_model, converse).await?;
        self.receipts.check_stream().await?;
        self.check_unchanged(binding, &pending).await?;

        if !authorize(revision).await {
            return Err(ProviderProbeError::Denied);
        }
        let issued_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| ProviderProbeError::Clock)?
            .as_secs();
        let expires_at = issued_at
            .checked_add(RECEIPT_LIFETIME.as_secs())
            .ok_or(ProviderProbeError::Clock)?;
        let record = ReceiptRecord {
            kind: match (converse, command) {
                (true, Some(_)) => ValidationKind::BedrockConverseBearerActivationV2,
                (true, None) => ValidationKind::BedrockConverseBearerActivationV1,
                (false, Some(_)) => ValidationKind::OpenaiResponsesBearerActivationV3,
                (false, None) => ValidationKind::OpenaiResponsesBearerActivationV2,
            },
            command_id: command,
            tenant: binding.tenant().as_str().to_owned(),
            revision: revision.as_u64(),
            connection_id: route.connection_id.to_owned(),
            binding_id: route.binding_id.to_owned(),
            configuration_sha256: hex::encode(route.configuration_digest.as_bytes()),
            binding_configuration_sha256: hex::encode(route.binding_digest.as_bytes()),
            base_url: route.base_url.to_owned(),
            served_model: self.approved.served_model.clone(),
            provider_revision: route.provider_revision.map(str::to_owned),
            catalog_model_id: self.approved.catalog_model_id.clone(),
            catalog_version: self.approved.catalog_version.clone(),
            catalog_definition_sha256: hex::encode(self.approved.catalog_digest.as_bytes()),
            provider_subject: SubjectEvidence::Unavailable,
            credential_pin: Some(credential_pin),
            issued_at,
            expires_at,
        };
        let (id, payload) = encode_receipt(&record)?;
        if command.is_some() {
            if !link(id.clone()).await {
                return Err(ProviderProbeError::UnconfirmedPublish);
            }
            self.receipts.check_stream().await?;
            self.check_unchanged(binding, &pending).await?;
            if !authorize(revision).await {
                return Err(ProviderProbeError::Denied);
            }
        }
        publish_encoded(&self.receipts, binding.tenant(), id, payload).await
    }

    async fn check_unchanged(
        &self,
        binding: &ModelCredentialBinding,
        pending: &ProviderConnectionSnapshot,
    ) -> Result<(), ProviderProbeError> {
        let current = self.management.read(binding.tenant(), binding.connection_id()).await?;
        if &current != pending {
            return Err(ProviderProbeError::ConnectionChanged);
        }
        Ok(())
    }
}

#[derive(Serialize)]
struct ProbeRequest<'a> {
    model: &'a str,
    input: &'static str,
    max_output_tokens: u8,
    store: bool,
    stream: bool,
}

fn probe_request(uri: &Uri, model: &str) -> Result<Request<Vec<u8>>, ProviderProbeError> {
    let payload = serde_json::to_vec(&ProbeRequest {
        model,
        input: "Reply with OK.",
        max_output_tokens: MAX_OUTPUT_TOKENS,
        store: false,
        stream: false,
    })
    .map_err(|_| ProviderProbeError::Request)?;
    json_request(uri, payload)
}

fn json_request(uri: &Uri, payload: Vec<u8>) -> Result<Request<Vec<u8>>, ProviderProbeError> {
    Request::post(uri.clone())
        .header(ACCEPT, "application/json")
        .header(CONTENT_TYPE, "application/json")
        .body(payload)
        .map_err(|_| ProviderProbeError::Request)
}

#[derive(Deserialize)]
struct ProbeResponse {
    model: String,
    status: String,
}

async fn read_probe(
    mut response: ProviderResponse,
    expected_model: &str,
    converse: bool,
) -> Result<(), ProviderProbeError> {
    if response.status() != StatusCode::OK {
        return Err(ProviderProbeError::Declined);
    }
    let mut types = response.headers().get_all(CONTENT_TYPE).iter();
    let json = types
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|content_type| content_type.split(';').next())
        .is_some_and(|content_type| content_type.trim().eq_ignore_ascii_case("application/json"));
    if !json || types.next().is_some() {
        return Err(ProviderProbeError::Response);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > MAX_RESPONSE_BYTES.saturating_sub(body.len()) {
            return Err(ProviderProbeError::ResponseTooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    if converse {
        return bedrock::decode_response(&body)
            .filter(|reply| reply.output_tokens <= u32::from(MAX_OUTPUT_TOKENS))
            .map(drop)
            .ok_or(ProviderProbeError::Response);
    }
    verify_probe(&body, expected_model)
}

fn verify_probe(body: &[u8], expected_model: &str) -> Result<(), ProviderProbeError> {
    let response: ProbeResponse = serde_json::from_slice(body).map_err(|_| ProviderProbeError::Response)?;
    if response.model != expected_model || response.status != "completed" {
        return Err(ProviderProbeError::Response);
    }
    Ok(())
}

#[cfg(test)]
pub(super) async fn publish_receipt(
    receipts: &ProviderValidationReceipts,
    tenant: &TenantAccount,
    record: &ReceiptRecord,
) -> Result<ProviderValidationId, ProviderProbeError> {
    let (id, payload) = encode_receipt(record)?;
    publish_encoded(receipts, tenant, id, payload).await
}

fn encode_receipt(record: &ReceiptRecord) -> Result<(ProviderValidationId, Vec<u8>), ProviderProbeError> {
    let payload = serde_json::to_vec(record).map_err(|_| ProviderProbeError::UnconfirmedPublish)?;
    let id = ProviderValidationId::parse(hex::encode(Sha256Digest::of(&payload).as_bytes()))
        .map_err(|_| ProviderProbeError::UnconfirmedPublish)?;
    Ok((id, payload))
}

async fn publish_encoded(
    receipts: &ProviderValidationReceipts,
    tenant: &TenantAccount,
    id: ProviderValidationId,
    payload: Vec<u8>,
) -> Result<ProviderValidationId, ProviderProbeError> {
    let subject = receipt_subject(tenant, &id)?;
    let request = PublishMessage::build()
        .payload(payload.into())
        .expected_stream(PROVIDER_VALIDATION_STREAM)
        .expected_last_subject_sequence(0)
        .outbound_message(subject);
    let ack = receipts
        .context
        .publish_message(request)
        .await
        .map_err(ProviderProbeError::Publish)?
        .await
        .map_err(ProviderProbeError::Publish)?;
    if ack.stream != PROVIDER_VALIDATION_STREAM || ack.sequence == 0 || ack.duplicate {
        return Err(ProviderProbeError::UnconfirmedPublish);
    }
    Ok(id)
}

/// Accept only model identifiers ending in a real calendar date.
pub fn is_dated_model(model: &str) -> bool {
    let mut parts = model.rsplitn(4, '-');
    let (Some(day), Some(month), Some(year), Some(name)) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    if day.len() != 2
        || month.len() != 2
        || year.len() != 4
        || ![day, month, year]
            .iter()
            .all(|value| value.bytes().all(|byte| byte.is_ascii_digit()))
        || name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
    {
        return false;
    }
    let (Ok(day), Ok(month), Ok(year)) = (day.parse::<u8>(), month.parse::<u8>(), year.parse::<u16>()) else {
        return false;
    };
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    year != 0 && (1..=days).contains(&day)
}

#[cfg(test)]
pub(super) mod tests;
