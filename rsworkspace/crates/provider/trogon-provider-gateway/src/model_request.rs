//! Operator-scoped invocation using an admitted connection and native custody.

use std::path::Path;

use axum::body::Bytes;
use axum::http::header::{ACCEPT, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, Request, Uri};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use trogon_credential_domain::{AuditCorrelationId, CredentialId, CredentialKey, CredentialOwnerId, RuntimeServiceId};
use trogon_decider::{Decider, evaluate_decision};
use trogon_model_access::provider_connection::commands::domain::{
    CredentialBindingId, ProviderConnectionId, Sha256Digest,
};
use trogon_model_access::provider_connection::commands::{ProviderConnectionState, RegisterProviderConnection};
use trogon_model_access::provider_connection::credential_release::{
    ModelCredentialBinding, ModelCredentialMapping, ModelCredentialMappings, ModelCredentialRelease,
};
use trogon_model_access::provider_connection::custody_inventory::ProviderCustodyInventory;
use trogon_model_access::provider_connection::history::ProviderConnectionHistory;
use trogon_model_access::provider_connection::transport::{
    ProviderResponse, ProviderTransport, ProviderTransportError,
};
use trogon_model_access::provider_connection::validation::ProviderValidationReceipts;
use trogon_model_access::provider_connection::validator::Endpoint;
use trogon_model_access::provider_connection::{
    RefusedAuthenticationError, anthropic, bedrock, chat_completions, configuration_supports_scheme,
    executable_authentication, google,
};
use trogon_nats::NatsConfig;
use trogon_provider_gateway::operator::{OperatorError, connect_operator, validate_nats_security};
use trogon_secrets_client::{ReleaseClient, ReleaseClientConfig, RuntimeService, ServiceXkey, TenantAccount};
use trogon_std::env::SystemEnv;
use trogon_std::time::SystemClock;
use trogonai_identity_proto::trogonai::agents::agents::v1alpha1::Digest;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_model_access_proto::provider_connections::{state::v1alpha1 as state_v1, v1alpha1};

use crate::constants::{MAX_REQUEST_BYTES, NATS_TIMEOUT, PROVIDER_TIMEOUT};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    tenant: String,
    runtime_service: String,
    secrets_service_xkey: String,
    pub(crate) history_stream: String,
    pub(crate) history_subject_prefix: String,
    connection_id: String,
    binding_id: String,
    connection_sha256: Option<String>,
    binding_sha256: Option<String>,
    secret_ref: Option<String>,
    credential_owner: Option<String>,
    credential_id: Option<String>,
    model: String,
}

pub(crate) struct Route {
    pub(crate) tenant: TenantAccount,
    pub(crate) connection_id: ProviderConnectionId,
    pub(crate) binding: ModelCredentialBinding,
    pub(crate) model: String,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum PendingRouteError {
    #[error("the registration does not match the configured connection")]
    ConnectionMismatch,
    #[error("the registration cannot produce a pending connection")]
    InvalidRegistration,
    #[error(transparent)]
    Settings(#[from] ModelRequestError),
    #[error(transparent)]
    RefusedAuthentication(#[from] RefusedAuthenticationError),
    #[error("the registration does not match the approved custody mapping")]
    CredentialMappingDenied,
}

impl Route {
    pub(crate) fn preview_registration(
        &self,
        command: &RegisterProviderConnection,
    ) -> Result<ProviderConnectionState, PendingRouteError> {
        if command.stream_id() != &self.connection_id {
            return Err(PendingRouteError::ConnectionMismatch);
        }
        let (pending, _) = evaluate_decision(ProviderConnectionState::default(), command)
            .map_err(|_| PendingRouteError::InvalidRegistration)?;
        // Refused here so no custody record is read for a binding that cannot be served.
        check_pending_authentication(&pending)?;
        Ok(pending)
    }

    pub(crate) fn check_pending(
        &self,
        pending: &ProviderConnectionState,
        mappings: &ModelCredentialMappings,
    ) -> Result<(), PendingRouteError> {
        check_pending_authentication(pending)?;
        let uri = configured_uri(pending, &self.model, true)?;
        let Some(state_v1::state::State::Present(connection)) = pending.state.as_ref() else {
            return Err(PendingRouteError::Settings(ModelRequestError::RouteDenied));
        };
        let Some(configuration) = connection.configuration.as_option() else {
            return Err(PendingRouteError::Settings(ModelRequestError::RouteDenied));
        };
        if !configured_driver_supports_binding(connection, configuration) {
            return Err(PendingRouteError::Settings(ModelRequestError::RouteDenied));
        }
        mappings
            .verify_pending_binding(&self.binding, pending, &uri)
            .map_err(|_| PendingRouteError::CredentialMappingDenied)
    }
}

fn check_pending_authentication(pending: &ProviderConnectionState) -> Result<(), RefusedAuthenticationError> {
    let Some(state_v1::state::State::Present(connection)) = pending.state.as_ref() else {
        return Ok(());
    };
    let pending_bindings = connection
        .bindings
        .iter()
        .filter(|binding| binding.lifecycle.as_known() == Some(v1alpha1::CredentialBindingLifecycle::Pending));
    for binding in pending_bindings {
        if let Some(binding) = binding.binding.as_option() {
            executable_authentication(binding.configuration.as_option())?;
        }
    }
    Ok(())
}

pub(crate) enum CredentialSource {
    Configured(ModelCredentialMappings),
    CustodyInventory,
}

impl CredentialSource {
    pub(crate) fn requires_pin(&self) -> bool {
        matches!(self, Self::CustodyInventory)
    }

    pub(crate) async fn resolve(
        self,
        jetstream: &async_nats::jetstream::Context,
        route: &Route,
        state: &ProviderConnectionState,
    ) -> Result<ModelCredentialMappings, ModelRequestError> {
        match self {
            Self::Configured(mappings) => Ok(mappings),
            Self::CustodyInventory => ProviderCustodyInventory::open(jetstream)
                .await
                .map_err(|_| ModelRequestError::Credential)?
                .resolve(&route.binding, state)
                .await
                .map_err(|_| ModelRequestError::Credential),
        }
    }
}

#[derive(Deserialize)]
struct ResponsesRequest {
    model: String,
    stream: bool,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ModelRequestError {
    #[error("failed to read operator model request settings")]
    ReadSettings(#[source] std::io::Error),
    #[error("invalid operator model request settings")]
    InvalidSettings,
    #[error("invalid operator model request setting: {0}")]
    InvalidSetting(&'static str),
    #[error("failed to read model request")]
    ReadRequest(#[source] std::io::Error),
    #[error("model request exceeds the request size limit")]
    RequestTooLarge,
    #[error("request must contain the configured model and enable streaming")]
    InvalidRequest,
    #[error(transparent)]
    Operator(#[from] OperatorError),
    #[error("could not read protected provider connection history")]
    History,
    #[error("provider connection does not admit this model and managed protocol route")]
    RouteDenied,
    #[error("provider connection changed before send")]
    RouteChanged,
    #[error("could not prepare the approved provider HTTPS transport")]
    Transport,
    #[error("bound provider credential could not be released for this request")]
    Credential,
    #[error("bound provider credential expired before send")]
    CredentialExpired,
    #[error("provider request did not yield a response")]
    ProviderRequest,
    #[error("provider returned a redirect")]
    ProviderRedirect,
    #[error("provider returned HTTP {0}")]
    ProviderStatus(u16),
    #[error("provider did not return a managed event stream")]
    InvalidProviderResponse,
    #[error("provider event stream was interrupted")]
    ProviderStream,
    #[error("failed to write model response")]
    WriteResponse(#[source] std::io::Error),
}

struct ModelResponse {
    response: ProviderResponse,
    validators: ResponseValidators,
}

impl ModelResponse {
    async fn chunk(&mut self) -> Result<Option<Bytes>, ModelRequestError> {
        let chunk = self
            .response
            .chunk()
            .await
            .map_err(|_| ModelRequestError::ProviderStream)?;
        if let Some(chunk) = &chunk {
            self.validators.push(chunk)?;
        }
        Ok(chunk)
    }

    fn finish(&self) -> Result<(), ModelRequestError> {
        self.validators.finish()
    }
}

struct ResponseValidators {
    chat: Option<chat_completions::StreamValidator>,
    anthropic: Option<anthropic::StreamValidator>,
    google: Option<google::StreamValidator>,
}

impl ResponseValidators {
    fn new(protocol: v1alpha1::ProviderProtocol, model: &str) -> Self {
        Self {
            chat: (protocol == v1alpha1::ProviderProtocol::OpenaiChatCompletions)
                .then(|| chat_completions::StreamValidator::new(model)),
            anthropic: (protocol == v1alpha1::ProviderProtocol::AnthropicMessages)
                .then(|| anthropic::StreamValidator::new(model)),
            google: (protocol == v1alpha1::ProviderProtocol::GeminiGenerateContent).then(google::StreamValidator::new),
        }
    }

    fn push(&mut self, bytes: &[u8]) -> Result<(), ModelRequestError> {
        if let Some(validator) = &mut self.chat {
            validator
                .push(bytes)
                .map_err(|_| ModelRequestError::InvalidProviderResponse)?;
        }
        if let Some(validator) = &mut self.anthropic {
            validator
                .push(bytes)
                .map_err(|_| ModelRequestError::InvalidProviderResponse)?;
        }
        if let Some(validator) = &mut self.google {
            validator
                .push(bytes)
                .map_err(|_| ModelRequestError::InvalidProviderResponse)?;
        }
        Ok(())
    }

    fn finish(&self) -> Result<(), ModelRequestError> {
        if let Some(validator) = &self.chat {
            validator
                .finish()
                .map_err(|_| ModelRequestError::InvalidProviderResponse)?;
        }
        if let Some(validator) = &self.anthropic {
            validator
                .finish()
                .map_err(|_| ModelRequestError::InvalidProviderResponse)?;
        }
        if let Some(validator) = &self.google {
            validator
                .finish()
                .map_err(|_| ModelRequestError::InvalidProviderResponse)?;
        }
        Ok(())
    }
}

pub(crate) async fn run(path: &Path) -> Result<(), ModelRequestError> {
    let settings = Settings::read(path)?;
    let nats = NatsConfig::from_env(&SystemEnv);
    validate_nats_security(&nats)?;

    let mut request = Vec::new();
    tokio::io::stdin()
        .take(MAX_REQUEST_BYTES + 1)
        .read_to_end(&mut request)
        .await
        .map_err(ModelRequestError::ReadRequest)?;
    if request.len() as u64 > MAX_REQUEST_BYTES {
        return Err(ModelRequestError::RequestTooLarge);
    }
    let client = connect_operator(&nats).await?;
    let mut response = invoke(settings, client, request).await?;
    let mut output = tokio::io::stdout();
    while let Some(chunk) = response.chunk().await? {
        output
            .write_all(&chunk)
            .await
            .map_err(ModelRequestError::WriteResponse)?;
        output.flush().await.map_err(ModelRequestError::WriteResponse)?;
    }
    response.finish()?;
    Ok(())
}

async fn invoke(
    settings: Settings,
    client: async_nats::Client,
    request: Vec<u8>,
) -> Result<ModelResponse, ModelRequestError> {
    let (route, credentials, release_config) = settings.authority()?;
    let jetstream = async_nats::jetstream::new(client.clone());
    let stream = jetstream
        .get_stream(&settings.history_stream)
        .await
        .map_err(|_| ModelRequestError::History)?;
    let history = ProviderConnectionHistory::new(stream, &settings.history_subject_prefix)
        .map_err(|_| ModelRequestError::History)?;
    let correlation =
        AuditCorrelationId::new(uuid::Uuid::new_v4().to_string()).map_err(|_| ModelRequestError::InvalidSettings)?;

    let (state, receipt_id) =
        tokio::time::timeout(NATS_TIMEOUT, history.load_active(&route.tenant, &route.connection_id))
            .await
            .map_err(|_| ModelRequestError::History)?
            .map_err(|_| ModelRequestError::History)?
            .ok_or(ModelRequestError::RouteDenied)?;
    let receipts = ProviderValidationReceipts::open(&jetstream)
        .await
        .map_err(|_| ModelRequestError::Credential)?;
    let pin = receipts
        .active_credential_pin(&route.tenant, &state, &receipt_id)
        .await
        .map_err(|_| ModelRequestError::Credential)?;
    if credentials.requires_pin() && pin.is_none() {
        return Err(ModelRequestError::Credential);
    }
    let mappings = credentials.resolve(&jetstream, &route, &state).await?;
    let release = ModelCredentialRelease::new(mappings, ReleaseClient::new(client, SystemClock, release_config));
    let (uri, mut protocol_headers) = request_endpoint(&state, &route.model, &request)?;
    let anthropic_version = protocol_headers.remove("anthropic-version");
    let transport = ProviderTransport::prepare(&uri, PROVIDER_TIMEOUT)
        .await
        .map_err(|_| ModelRequestError::Transport)?;
    let mut outbound = Request::post(uri.clone())
        .body(request)
        .map_err(|_| ModelRequestError::InvalidRequest)?;
    *outbound.headers_mut() = protocol_headers;
    let authorized = match pin {
        Some(pin) => {
            release
                .authorize_pinned_request(
                    &route.binding,
                    &state,
                    &uri,
                    correlation.clone(),
                    outbound,
                    (pin.version(), pin.credential_digest()),
                )
                .await
        }
        None => {
            release
                .authorize_request(&route.binding, &state, &uri, correlation.clone(), outbound)
                .await
        }
    }
    .map_err(|_| ModelRequestError::Credential)?;
    let authorized = if anthropic_version.is_some() {
        authorized.with_anthropic_version()
    } else {
        authorized
    };

    // A revoke or other change during egress preparation or credential release
    // prevents the send. This read is not an atomic send/revocation fence.
    if load_current(&history, &route).await? != state {
        return Err(ModelRequestError::RouteChanged);
    }
    tracing::info!(correlation_id = %correlation, connection_id = %route.connection_id, "sending pinned model request");
    let response = transport.send(authorized).await.map_err(send_error)?;
    let status = response.status();
    tracing::info!(correlation_id = %correlation, status = status.as_u16(), "model provider responded");
    validate_response(response, configured_protocol_value(&state)?, &route.model)
}

fn send_error(error: ProviderTransportError) -> ModelRequestError {
    match error {
        ProviderTransportError::AuthorizationExpired(_) => ModelRequestError::CredentialExpired,
        ProviderTransportError::RedirectDenied => ModelRequestError::ProviderRedirect,
        ProviderTransportError::NoResponse => ModelRequestError::ProviderRequest,
        _ => ModelRequestError::Transport,
    }
}

async fn load_current(
    history: &ProviderConnectionHistory,
    route: &Route,
) -> Result<ProviderConnectionState, ModelRequestError> {
    tokio::time::timeout(NATS_TIMEOUT, history.load(&route.tenant, &route.connection_id))
        .await
        .map_err(|_| ModelRequestError::History)?
        .map_err(|_| ModelRequestError::History)
}

fn validate_request(bytes: &[u8], model: &str) -> Result<(), ModelRequestError> {
    let request: ResponsesRequest = serde_json::from_slice(bytes).map_err(|_| ModelRequestError::InvalidRequest)?;
    if !request.stream || request.model != model {
        return Err(ModelRequestError::InvalidRequest);
    }
    Ok(())
}

fn responses_uri(state: &ProviderConnectionState, model: &str) -> Result<Uri, ModelRequestError> {
    let Some(state_v1::state::State::Present(connection)) = state.state.as_ref() else {
        return Err(ModelRequestError::RouteDenied);
    };
    if connection.lifecycle.as_known() != Some(v1alpha1::ProviderConnectionLifecycle::Active) {
        return Err(ModelRequestError::RouteDenied);
    }
    configured_responses_uri(state, model)
}

pub(crate) fn configured_responses_uri(state: &ProviderConnectionState, model: &str) -> Result<Uri, ModelRequestError> {
    let uri = configured_uri(state, model, false)?;
    if !configured_protocol(state, v1alpha1::ProviderProtocol::OpenaiResponses) {
        return Err(ModelRequestError::RouteDenied);
    }
    Ok(uri)
}

fn configured_anthropic_uri(state: &ProviderConnectionState, model: &str) -> Result<Uri, ModelRequestError> {
    let uri = configured_uri(state, model, false)?;
    if !configured_protocol(state, v1alpha1::ProviderProtocol::AnthropicMessages) {
        return Err(ModelRequestError::RouteDenied);
    }
    Ok(uri)
}

fn configured_google_uri(state: &ProviderConnectionState, model: &str) -> Result<Uri, ModelRequestError> {
    let uri = configured_uri(state, model, false)?;
    if !configured_protocol(state, v1alpha1::ProviderProtocol::GeminiGenerateContent) {
        return Err(ModelRequestError::RouteDenied);
    }
    Ok(uri)
}

fn configured_chat_completions_uri(state: &ProviderConnectionState, model: &str) -> Result<Uri, ModelRequestError> {
    let uri = configured_uri(state, model, false)?;
    if !configured_protocol(state, v1alpha1::ProviderProtocol::OpenaiChatCompletions) {
        return Err(ModelRequestError::RouteDenied);
    }
    Ok(uri)
}

fn configured_protocol(state: &ProviderConnectionState, expected: v1alpha1::ProviderProtocol) -> bool {
    configured_protocol_value(state).is_ok_and(|actual| actual == expected)
}

fn configured_protocol_value(state: &ProviderConnectionState) -> Result<v1alpha1::ProviderProtocol, ModelRequestError> {
    let Some(state_v1::state::State::Present(connection)) = state.state.as_ref() else {
        return Err(ModelRequestError::RouteDenied);
    };
    let Some(configuration) = connection.configuration.as_option() else {
        return Err(ModelRequestError::RouteDenied);
    };
    let [protocol] = configuration.supported_protocols.as_slice() else {
        return Err(ModelRequestError::RouteDenied);
    };
    protocol.as_known().ok_or(ModelRequestError::RouteDenied)
}

fn chat_output_limit_field(state: &ProviderConnectionState) -> Option<chat_completions::OutputLimitField> {
    let state_v1::state::State::Present(connection) = state.state.as_ref()? else {
        return None;
    };
    let configuration = connection.configuration.as_option()?;
    match configuration.open_ai_output_limit_field.as_ref()?.as_known()? {
        v1alpha1::OpenAiOutputLimitField::MaxTokens => Some(chat_completions::OutputLimitField::MaxTokens),
        v1alpha1::OpenAiOutputLimitField::MaxCompletionTokens => {
            Some(chat_completions::OutputLimitField::MaxCompletionTokens)
        }
        v1alpha1::OpenAiOutputLimitField::InferFromModel | v1alpha1::OpenAiOutputLimitField::Unspecified => None,
    }
}

fn request_endpoint(
    state: &ProviderConnectionState,
    model: &str,
    request: &[u8],
) -> Result<(Uri, axum::http::HeaderMap), ModelRequestError> {
    let Some(state_v1::state::State::Present(connection)) = state.state.as_ref() else {
        return Err(ModelRequestError::RouteDenied);
    };
    let Some(configuration) = connection.configuration.as_option() else {
        return Err(ModelRequestError::RouteDenied);
    };
    if !configured_driver_supports_binding(connection, configuration) {
        return Err(ModelRequestError::RouteDenied);
    }
    // This command only relays event streams. Both Bedrock APIs reply with one finite document.
    if configured_protocol(state, v1alpha1::ProviderProtocol::BedrockModelInvoke)
        || configured_protocol(state, v1alpha1::ProviderProtocol::BedrockConverse)
    {
        return Err(ModelRequestError::RouteDenied);
    }
    if configured_protocol(state, v1alpha1::ProviderProtocol::AnthropicMessages) {
        let uri = configured_anthropic_uri(state, model)?;
        if !anthropic::validate_request(request, model) {
            return Err(ModelRequestError::InvalidRequest);
        }
        return Ok((uri, anthropic::request_headers()));
    }
    if configured_protocol(state, v1alpha1::ProviderProtocol::GeminiGenerateContent) {
        let uri = configured_google_uri(state, model)?;
        if !google::validate_request(request) {
            return Err(ModelRequestError::InvalidRequest);
        }
        return Ok((uri, streaming_headers()));
    }
    if configured_protocol(state, v1alpha1::ProviderProtocol::OpenaiChatCompletions) {
        let uri = configured_chat_completions_uri(state, model)?;
        let output_limit = chat_output_limit_field(state).ok_or(ModelRequestError::RouteDenied)?;
        if !chat_completions::validate_request(request, model, output_limit) {
            return Err(ModelRequestError::InvalidRequest);
        }
        return Ok((uri, streaming_headers()));
    }
    validate_request(request, model)?;
    let uri = responses_uri(state, model)?;
    Ok((uri, streaming_headers()))
}

fn streaming_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
    headers
}

// The operator streaming command supports the managed Responses and Anthropic
// Messages boundaries. Management also verifies the exact provider destination
// before checking a pending binding.
fn configured_uri(state: &ProviderConnectionState, model: &str, management: bool) -> Result<Uri, ModelRequestError> {
    let Some(state_v1::state::State::Present(connection)) = state.state.as_ref() else {
        return Err(ModelRequestError::RouteDenied);
    };
    let configuration = connection
        .configuration
        .as_option()
        .ok_or(ModelRequestError::RouteDenied)?;
    if configuration.access_scope.as_known() != Some(v1alpha1::ProviderAccessScope::Managed)
        || connection
            .routing_policy
            .as_option()
            .and_then(|policy| policy.eligibility.as_known())
            != Some(v1alpha1::ProviderRoutingEligibility::Enabled)
        || !configuration
            .allowed_models
            .iter()
            .any(|offering| offering.identifier.as_option().is_some_and(|id| id.value == model))
    {
        return Err(ModelRequestError::RouteDenied);
    }
    let Some(v1alpha1::provider_endpoint::Endpoint::Network(endpoint)) = configuration
        .endpoint
        .as_option()
        .and_then(|endpoint| endpoint.endpoint.as_ref())
    else {
        return Err(ModelRequestError::RouteDenied);
    };
    if configuration.provider.value == "bedrock" {
        if management && configuration.supported_protocols.len() == 1 && configuration.allowed_models.len() == 1 {
            let uri = match configuration.supported_protocols[0].as_known() {
                Some(v1alpha1::ProviderProtocol::BedrockConverse) => bedrock::converse_uri(&endpoint.base_url, model),
                Some(v1alpha1::ProviderProtocol::BedrockModelInvoke) => {
                    bedrock::invoke_model_uri(&endpoint.base_url, model)
                }
                _ => None,
            };
            return uri.ok_or(ModelRequestError::RouteDenied);
        }
        return Err(ModelRequestError::RouteDenied);
    }
    if configuration.provider.value == "anthropic" {
        if configuration.supported_protocols.len() == 1
            && configuration.supported_protocols[0].as_known() == Some(v1alpha1::ProviderProtocol::AnthropicMessages)
        {
            return anthropic::messages_uri(&endpoint.base_url, model).ok_or(ModelRequestError::RouteDenied);
        }
        return Err(ModelRequestError::RouteDenied);
    }
    if configuration.provider.value == "google-gemini" {
        if configuration.supported_protocols.len() == 1
            && configuration.supported_protocols[0].as_known()
                == Some(v1alpha1::ProviderProtocol::GeminiGenerateContent)
        {
            let uri = if management {
                google::generate_content_uri(&endpoint.base_url, model)
            } else {
                google::stream_generate_content_uri(&endpoint.base_url, model)
            };
            return uri.ok_or(ModelRequestError::RouteDenied);
        }
        return Err(ModelRequestError::RouteDenied);
    }
    if configuration.provider.value == "openai"
        && configuration.supported_protocols.len() == 1
        && configuration.supported_protocols[0].as_known() == Some(v1alpha1::ProviderProtocol::OpenaiChatCompletions)
    {
        return chat_completions::chat_completions_uri(&endpoint.base_url).ok_or(ModelRequestError::RouteDenied);
    }
    // The generic path is the reviewed OpenAI Responses driver. Keep the
    // provider and protocol pair exact so an unreviewed provider cannot fall
    // through to a synthesized `/responses` URL.
    if configuration.provider.value != "openai" {
        return Err(ModelRequestError::RouteDenied);
    }
    if configuration.supported_protocols.len() != 1
        || configuration.supported_protocols[0].as_known() != Some(v1alpha1::ProviderProtocol::OpenaiResponses)
    {
        return Err(ModelRequestError::RouteDenied);
    }
    if endpoint.base_url != Endpoint::OpenAi.base_url() {
        return Err(ModelRequestError::RouteDenied);
    }
    let mut url = url::Url::parse(&endpoint.base_url).map_err(|_| ModelRequestError::RouteDenied)?;
    url.path_segments_mut()
        .map_err(|_| ModelRequestError::RouteDenied)?
        .pop_if_empty()
        .push("responses");
    url.as_str().parse().map_err(|_| ModelRequestError::RouteDenied)
}

fn configured_driver_supports_binding(
    connection: &state_v1::ProviderConnection,
    configuration: &v1alpha1::ProviderConnectionConfiguration,
) -> bool {
    let binding_lifecycle = match connection.lifecycle.as_known() {
        Some(v1alpha1::ProviderConnectionLifecycle::Pending) => v1alpha1::CredentialBindingLifecycle::Pending,
        Some(v1alpha1::ProviderConnectionLifecycle::Active) => v1alpha1::CredentialBindingLifecycle::Active,
        _ => return false,
    };
    let Some(binding) = connection
        .bindings
        .iter()
        .find(|binding| binding.lifecycle.as_known() == Some(binding_lifecycle))
        .and_then(|binding| binding.binding.as_option())
    else {
        return false;
    };
    let Ok(authentication) = executable_authentication(binding.configuration.as_option()) else {
        return false;
    };
    configuration_supports_scheme(configuration, authentication.authorization.as_known())
}

fn validate_response(
    response: ProviderResponse,
    protocol: v1alpha1::ProviderProtocol,
    model: &str,
) -> Result<ModelResponse, ModelRequestError> {
    if !response.status().is_success() {
        return Err(ModelRequestError::ProviderStatus(response.status().as_u16()));
    }
    let expected_content_type = expected_response_content_type(protocol);
    if !content_type_is(response.headers(), expected_content_type) {
        return Err(ModelRequestError::InvalidProviderResponse);
    }
    Ok(ModelResponse {
        response,
        validators: ResponseValidators::new(protocol, model),
    })
}

fn expected_response_content_type(protocol: v1alpha1::ProviderProtocol) -> &'static str {
    let expects_event_stream = matches!(
        protocol,
        v1alpha1::ProviderProtocol::OpenaiResponses
            | v1alpha1::ProviderProtocol::OpenaiChatCompletions
            | v1alpha1::ProviderProtocol::AnthropicMessages
            | v1alpha1::ProviderProtocol::GeminiGenerateContent
    );
    if expects_event_stream {
        "text/event-stream"
    } else {
        "application/json"
    }
}

fn content_type_is(headers: &HeaderMap, expected: &str) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case(expected))
}

impl Settings {
    pub(crate) fn read(path: &Path) -> Result<Self, ModelRequestError> {
        let content = std::fs::read_to_string(path).map_err(ModelRequestError::ReadSettings)?;
        toml::from_str(&content).map_err(|_| ModelRequestError::InvalidSettings)
    }

    pub(crate) fn authority(&self) -> Result<(Route, CredentialSource, ReleaseClientConfig), ModelRequestError> {
        let tenant = setting(TenantAccount::parse(&self.tenant), "tenant")?;
        let connection_id = setting(ProviderConnectionId::parse(&self.connection_id), "connection_id")?;
        let binding_id = setting(CredentialBindingId::parse(&self.binding_id), "binding_id")?;
        let binding = ModelCredentialBinding::new(tenant.clone(), connection_id.clone(), binding_id);
        let credentials = match (
            self.connection_sha256.as_deref(),
            self.binding_sha256.as_deref(),
            self.secret_ref.as_deref(),
            self.credential_owner.as_deref(),
            self.credential_id.as_deref(),
        ) {
            (None, None, None, None, None) => CredentialSource::CustodyInventory,
            (Some(connection), Some(binding_digest), Some(reference), Some(owner), Some(credential)) => {
                let owner = setting(CredentialOwnerId::new(owner), "credential_owner")?;
                let credential = setting(CredentialId::new(credential), "credential_id")?;
                let mapping = setting(
                    ModelCredentialMapping::new(
                        binding.clone(),
                        digest(connection, "connection_sha256")?,
                        digest(binding_digest, "binding_sha256")?,
                        SecretRef {
                            id: reference.to_owned(),
                        },
                        CredentialKey::new(owner, credential),
                    ),
                    "custody binding",
                )?;
                CredentialSource::Configured(setting(ModelCredentialMappings::new([mapping]), "custody binding")?)
            }
            _ => return Err(ModelRequestError::InvalidSetting("partial legacy custody mapping")),
        };
        let service = setting(RuntimeServiceId::new(&self.runtime_service), "runtime_service")?;
        let service = setting(RuntimeService::new(&service), "runtime_service")?;
        let xkey = setting(
            ServiceXkey::from_public_key(&self.secrets_service_xkey),
            "secrets_service_xkey",
        )?;
        if self.model.is_empty() {
            return Err(ModelRequestError::InvalidSetting("model"));
        }
        Ok((
            Route {
                tenant,
                connection_id,
                binding,
                model: self.model.clone(),
            },
            credentials,
            ReleaseClientConfig::new(service, xkey),
        ))
    }
}

pub(crate) fn digest(value: &str, name: &'static str) -> Result<Sha256Digest, ModelRequestError> {
    let value = setting(hex::decode(value), name)?;
    setting(
        Sha256Digest::from_digest(&Digest {
            algorithm: "sha256".to_owned(),
            value,
        }),
        name,
    )
}

fn setting<T, E>(value: Result<T, E>, name: &'static str) -> Result<T, ModelRequestError> {
    value.map_err(|_| ModelRequestError::InvalidSetting(name))
}

#[cfg(test)]
mod tests;
