//! Operator-scoped invocation using an admitted connection and native custody.

use std::path::Path;
use std::time::Duration;

use axum::http::header::{ACCEPT, CONTENT_TYPE};
use axum::http::{Request, Uri};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use trogon_credential_domain::{AuditCorrelationId, CredentialId, CredentialKey, CredentialOwnerId, RuntimeServiceId};
use trogon_nats::{NatsAuth, NatsConfig, NatsTls};
use trogon_provider_gateway::provider_connection::commands::ProviderConnectionState;
use trogon_provider_gateway::provider_connection::commands::domain::{
    CredentialBindingId, ProviderConnectionId, Sha256Digest,
};
use trogon_provider_gateway::provider_connection::credential_release::{
    AuthorizedModelRequest, ModelCredentialBinding, ModelCredentialMapping, ModelCredentialMappings,
    ModelCredentialRelease,
};
use trogon_provider_gateway::provider_connection::history::ProviderConnectionHistory;
use trogon_provider_gateway::provider_connection::transport::{
    ProviderResponse, ProviderTransport, ProviderTransportError,
};
use trogon_secrets_client::{ReleaseClient, ReleaseClientConfig, RuntimeService, ServiceXkey, TenantAccount};
use trogon_std::env::SystemEnv;
use trogon_std::time::SystemClock;
use trogonai_proto::agents::agents::v1alpha1::Digest;
use trogonai_proto::model_access::provider_connections::{state::v1alpha1 as state_v1, v1alpha1};
use trogonai_proto::secrets::v1alpha1::SecretRef;

const MAX_REQUEST_BYTES: u64 = 4 * 1024 * 1024;
pub(crate) const NATS_TIMEOUT: Duration = Duration::from_secs(10);
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(120);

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
    connection_sha256: String,
    binding_sha256: String,
    secret_ref: String,
    credential_owner: String,
    credential_id: String,
    model: String,
}

pub(crate) struct Route {
    pub(crate) tenant: TenantAccount,
    pub(crate) connection_id: ProviderConnectionId,
    pub(crate) binding: ModelCredentialBinding,
    pub(crate) model: String,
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
    #[error("provider operations require authenticated NATS over TLS")]
    NatsSecurity,
    #[error("could not connect to the configured NATS server")]
    NatsConnect,
    #[error("could not read protected provider connection history")]
    History,
    #[error("provider connection does not admit this model and Responses route")]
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
    #[error("provider did not return a Responses event stream")]
    InvalidProviderResponse,
    #[error("provider event stream was interrupted")]
    ProviderStream,
    #[error("failed to write model response")]
    WriteResponse(#[source] std::io::Error),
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
    validate_request(&request, &settings.model)?;

    let client = connect_operator(&nats).await?;
    let mut response = invoke(settings, client, request).await?;
    let mut output = tokio::io::stdout();
    while let Some(chunk) = response.chunk().await.map_err(|_| ModelRequestError::ProviderStream)? {
        output
            .write_all(&chunk)
            .await
            .map_err(ModelRequestError::WriteResponse)?;
        output.flush().await.map_err(ModelRequestError::WriteResponse)?;
    }
    Ok(())
}

pub(crate) async fn connect_operator(nats: &NatsConfig) -> Result<async_nats::Client, ModelRequestError> {
    validate_nats_security(nats)?;
    trogon_nats::connect_once(nats, nats.auth.clone(), NATS_TIMEOUT)
        .await
        .map_err(|_| ModelRequestError::NatsConnect)
}

fn validate_nats_security(settings: &NatsConfig) -> Result<(), ModelRequestError> {
    let Ok(NatsTls::Enabled { client_cert, .. }) = &settings.tls else {
        return Err(ModelRequestError::NatsSecurity);
    };
    if matches!(settings.auth, NatsAuth::None) && client_cert.is_none() {
        return Err(ModelRequestError::NatsSecurity);
    }
    Ok(())
}

async fn invoke(
    settings: Settings,
    client: async_nats::Client,
    request: Vec<u8>,
) -> Result<ProviderResponse, ModelRequestError> {
    let (route, mappings, release_config) = settings.authority()?;
    let stream = async_nats::jetstream::new(client.clone())
        .get_stream(&settings.history_stream)
        .await
        .map_err(|_| ModelRequestError::History)?;
    let history = ProviderConnectionHistory::new(stream, &settings.history_subject_prefix)
        .map_err(|_| ModelRequestError::History)?;
    let release = ModelCredentialRelease::new(mappings, ReleaseClient::new(client, SystemClock, release_config));
    let correlation =
        AuditCorrelationId::new(uuid::Uuid::new_v4().to_string()).map_err(|_| ModelRequestError::InvalidSettings)?;

    let state = load_current(&history, &route).await?;
    let uri = responses_uri(&state, &route.model)?;
    let transport = ProviderTransport::prepare(&uri, PROVIDER_TIMEOUT)
        .await
        .map_err(|_| ModelRequestError::Transport)?;
    let authorized = authorize(&release, &route, &state, &uri, &correlation, request).await?;

    // A revoke or other change during egress preparation or credential release
    // prevents the send. This read is not an atomic send/revocation fence.
    if load_current(&history, &route).await? != state {
        return Err(ModelRequestError::RouteChanged);
    }
    tracing::info!(correlation_id = %correlation, connection_id = %route.connection_id, "sending pinned model request");
    let response = transport.send(authorized).await.map_err(send_error)?;
    let status = response.status();
    tracing::info!(correlation_id = %correlation, status = status.as_u16(), "model provider responded");
    validate_response(response)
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

async fn authorize<N: trogon_nats::RequestClient>(
    release: &ModelCredentialRelease<N, SystemClock>,
    route: &Route,
    state: &ProviderConnectionState,
    uri: &Uri,
    correlation: &AuditCorrelationId,
    request: Vec<u8>,
) -> Result<AuthorizedModelRequest<Vec<u8>>, ModelRequestError>
where
    N::RequestError: 'static,
{
    let request = Request::post(uri.clone())
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "text/event-stream")
        .body(request)
        .map_err(|_| ModelRequestError::InvalidRequest)?;
    release
        .authorize_request(&route.binding, state, uri, correlation.clone(), request)
        .await
        .map_err(|_| ModelRequestError::Credential)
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
            .supported_protocols
            .iter()
            .any(|protocol| protocol.as_known() == Some(v1alpha1::ProviderProtocol::OpenaiResponses))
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
    let mut url = url::Url::parse(&endpoint.base_url).map_err(|_| ModelRequestError::RouteDenied)?;
    url.path_segments_mut()
        .map_err(|_| ModelRequestError::RouteDenied)?
        .pop_if_empty()
        .push("responses");
    url.as_str().parse().map_err(|_| ModelRequestError::RouteDenied)
}

fn validate_response(response: ProviderResponse) -> Result<ProviderResponse, ModelRequestError> {
    if !response.status().is_success() {
        return Err(ModelRequestError::ProviderStatus(response.status().as_u16()));
    }
    let is_event_stream = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("text/event-stream"));
    if !is_event_stream {
        return Err(ModelRequestError::InvalidProviderResponse);
    }
    Ok(response)
}

impl Settings {
    pub(crate) fn read(path: &Path) -> Result<Self, ModelRequestError> {
        let content = std::fs::read_to_string(path).map_err(ModelRequestError::ReadSettings)?;
        toml::from_str(&content).map_err(|_| ModelRequestError::InvalidSettings)
    }

    pub(crate) fn authority(&self) -> Result<(Route, ModelCredentialMappings, ReleaseClientConfig), ModelRequestError> {
        let tenant = setting(TenantAccount::parse(&self.tenant), "tenant")?;
        let connection_id = setting(ProviderConnectionId::parse(&self.connection_id), "connection_id")?;
        let binding_id = setting(CredentialBindingId::parse(&self.binding_id), "binding_id")?;
        let binding = ModelCredentialBinding::new(tenant.clone(), connection_id.clone(), binding_id);
        let owner = setting(CredentialOwnerId::new(&self.credential_owner), "credential_owner")?;
        let credential = setting(CredentialId::new(&self.credential_id), "credential_id")?;
        let mapping = setting(
            ModelCredentialMapping::new(
                binding.clone(),
                digest(&self.connection_sha256, "connection_sha256")?,
                digest(&self.binding_sha256, "binding_sha256")?,
                SecretRef {
                    id: self.secret_ref.clone(),
                },
                CredentialKey::new(owner, credential),
            ),
            "custody binding",
        )?;
        let mappings = setting(ModelCredentialMappings::new([mapping]), "custody binding")?;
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
            mappings,
            ReleaseClientConfig::new(service, xkey),
        ))
    }
}

fn digest(value: &str, name: &'static str) -> Result<Sha256Digest, ModelRequestError> {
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
