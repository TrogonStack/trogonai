//! xAI Grok subscription Responses transport.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamProvider};
use trogonai_harness_host::http::{HttpError, HttpTransport};
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::{
    CredentialAccountId, CredentialLease, CredentialSource, DirectCredentialLease, HttpStatus, ModelId, UnixMillis,
};

use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_types::ProviderCompletion;

use crate::direct_responses_stream::{
    decode_responses_stream, provider_error_for_response, read_error_body, responses_post, until_cancelled,
};
use crate::endpoint::ChatUrl;
use crate::provider::CredentialSeam;
use crate::responses_protocol::ReplayLimits;
use crate::responses_protocol::build_subscription_billing;
use crate::responses_reducer::{ReducerError, ResponsesStreamSink, StreamLimits};
use crate::responses_request::{ResponsesRequestData, ResponsesRequestError, write_responses_body};
use crate::responses_stream::{ConsumeResponsesSseError, consume_responses_sse};
use crate::sse::SseSource;
use crate::stall::StallWindow;
use crate::stream_failure::{StreamFailureKind, failure_kind};

mod constants;
pub use constants::{
    AGENT_STREAM_PROVIDER_NAME, DEFAULT_RESPONSES_ENDPOINT, MAX_ERROR_BODY_BYTES, MAX_PROVIDER_STATE_BYTES,
    MAX_SSE_AGGREGATE_BYTES, MAX_SSE_EVENTS, MAX_SSE_LINE_BYTES, MAX_TOOL_ARGUMENTS_BYTES, MAX_TOOL_CALLS,
    MAX_TOOL_IDENTITY_BYTES, RESPONSES_URL_ENV, REVIEWER_MODEL, TRANSFER_BUFFER_BYTES,
};

/// Why a Grok responses URL could not be resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GrokEndpointError {
    /// An end-to-end override was not a loopback HTTP URL.
    #[error("the end-to-end Grok responses URL must be loopback HTTP")]
    InvalidE2EEndpoint,
}

/// Resolves the Grok responses endpoint, honoring a loopback override when set.
///
/// # Errors
///
/// Returns [`GrokEndpointError`] when an override is present but not loopback HTTP.
pub fn resolve_responses_endpoint(override_url: Option<&str>) -> Result<String, GrokEndpointError> {
    if let Some(raw) = override_url {
        return ChatUrl::from_override(raw)
            .ok_or(GrokEndpointError::InvalidE2EEndpoint)
            .map(|endpoint| endpoint.as_str().to_owned());
    }
    Ok(DEFAULT_RESPONSES_ENDPOINT.to_owned())
}

/// Authorization headers one Grok stream request may carry.
#[derive(Debug, Default)]
pub struct GrokRequestAuth {
    /// The bearer token, when the runtime holds one locally.
    pub authorization: Option<String>,
    /// The Grok account id, when subscription headers apply.
    pub account_id: Option<String>,
    /// Whether subscription-only headers should be sent.
    pub include_subscription_headers: bool,
}

/// Builds Grok authorization headers for one stream request.
#[must_use]
pub fn request_auth_headers(lease: CredentialLease<'_>) -> GrokRequestAuth {
    match lease {
        CredentialLease::HostManaged => GrokRequestAuth::default(),
        CredentialLease::Direct(direct) => {
            let authorization = direct.secret.map(|secret| format!("Bearer {}", secret.expose()));
            GrokRequestAuth {
                authorization,
                account_id: direct.account_id.map(|account| account.as_str().to_owned()),
                include_subscription_headers: true,
            }
        }
    }
}

/// Extra HTTP headers one Grok SSE request carries beyond authorization.
#[must_use]
pub fn build_stream_headers(
    auth: &GrokRequestAuth,
    model: &str,
    session_id: Option<&str>,
    client_version: Option<&str>,
) -> Vec<(&'static str, String)> {
    let mut headers = vec![("accept", "text/event-stream".to_owned())];
    if auth.include_subscription_headers {
        headers.push(("X-XAI-Token-Auth", "xai-grok-cli".to_owned()));
        headers.push(("x-authenticateresponse", "authenticate-response".to_owned()));
    }
    if let Some(version) = client_version {
        headers.push(("x-grok-client-version", version.to_owned()));
    }
    headers.push(("x-grok-client-identifier", "trogonai".to_owned()));
    headers.push(("x-grok-model-override", model.to_owned()));
    if let Some(account_id) = &auth.account_id {
        headers.push(("x-grok-user-id", account_id.clone()));
    }
    if let Some(session_id) = session_id.filter(|value| !value.is_empty()) {
        headers.push(("x-grok-conv-id", session_id.to_owned()));
    }
    headers
}

/// Classifies one Grok HTTP status the way [`stream_prepared`] does.
#[must_use]
pub const fn classify_failure(status: HttpStatus) -> StreamFailureKind {
    failure_kind(status)
}

/// Why one Grok Responses SSE body could not be consumed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GrokSseError {
    /// One SSE event exceeded the line budget.
    #[error("xAI Grok SSE event is too large")]
    EventTooLarge,
    /// The SSE stream exceeded an aggregate budget.
    #[error("xAI Grok SSE stream exceeded a resource limit")]
    ResourceLimitExceeded,
    /// One SSE data payload was not JSON.
    #[error("xAI Grok SSE event is invalid")]
    InvalidEvent,
    /// The stream ended before a terminal event.
    #[error("xAI Grok stream ended before completion")]
    StreamIncomplete,
    /// Too many tool calls or an identity was too long.
    #[error("xAI Grok tool call limit exceeded")]
    ToolCallLimitExceeded,
    /// Tool arguments exceeded the configured limit.
    #[error("xAI Grok tool arguments are too large")]
    ToolArgumentsTooLarge,
    /// Cancellation was observed before the stream finished.
    #[error("xAI Grok stream cancelled")]
    Cancelled,
    /// Any other reduction failure.
    #[error("xAI Grok SSE reduction failed")]
    Other,
}

/// Maps a shared reducer failure to the Grok-specific error set.
#[must_use]
pub fn map_reducer_error(error: ReducerError) -> GrokSseError {
    match error {
        ReducerError::EventTooLarge => GrokSseError::EventTooLarge,
        ReducerError::StreamTooLarge | ReducerError::ResourceLimitExceeded => GrokSseError::ResourceLimitExceeded,
        ReducerError::InvalidEvent => GrokSseError::InvalidEvent,
        ReducerError::StreamIncomplete => GrokSseError::StreamIncomplete,
        ReducerError::ToolCallLimitExceeded => GrokSseError::ToolCallLimitExceeded,
        ReducerError::ToolArgumentsTooLarge => GrokSseError::ToolArgumentsTooLarge,
        ReducerError::Cancelled => GrokSseError::Cancelled,
        _ => GrokSseError::Other,
    }
}

/// Default stream limits for Grok Responses SSE.
#[must_use]
pub const fn stream_limits() -> StreamLimits {
    StreamLimits {
        aggregate_bytes: MAX_SSE_AGGREGATE_BYTES,
        count_json_bytes: false,
        events: MAX_SSE_EVENTS,
        tool_calls: MAX_TOOL_CALLS,
        tool_identity_bytes: MAX_TOOL_IDENTITY_BYTES,
        tool_arguments_bytes: MAX_TOOL_ARGUMENTS_BYTES,
        provider_state_bytes: MAX_PROVIDER_STATE_BYTES,
    }
}

/// Reads one Grok Responses SSE body into a completion.
///
/// # Errors
///
/// Returns [`GrokSseError`] when framing or reduction fails.
pub fn consume_sse<S: SseSource>(
    source: &mut S,
    cancel: &CancelToken,
    sink: &mut dyn ResponsesStreamSink,
    content_capture_limit: Option<usize>,
) -> Result<ProviderCompletion, GrokSseError> {
    consume_responses_sse(
        source,
        cancel,
        sink,
        content_capture_limit,
        stream_limits(),
        MAX_SSE_LINE_BYTES,
        Some(MAX_SSE_AGGREGATE_BYTES),
    )
    .map_err(map_consume_error)
}

fn map_consume_error(error: ConsumeResponsesSseError) -> GrokSseError {
    match error {
        ConsumeResponsesSseError::Reducer(reducer) => map_reducer_error(reducer),
        ConsumeResponsesSseError::Sse(sse) => match sse {
            crate::sse::SseError::Cancelled => GrokSseError::Cancelled,
            crate::sse::SseError::EventTooLarge => GrokSseError::EventTooLarge,
            crate::sse::SseError::StreamTooLarge => GrokSseError::ResourceLimitExceeded,
            crate::sse::SseError::ReadFailed => GrokSseError::Other,
        },
    }
}

/// Whether a Grok turn outlasted the deadline it was given.
#[must_use]
pub fn request_deadline_expired(now: UnixMillis, deadline: Option<UnixMillis>) -> bool {
    let Some(deadline) = deadline else {
        return false;
    };
    now.as_millis() >= deadline.as_millis()
}

/// Checks one Grok model name before a request is encoded or sent.
///
/// # Errors
///
/// Returns [`ResponsesRequestError::InvalidModel`] when the name is empty, too
/// long, or carries control bytes.
pub fn validate_model(model: &str) -> Result<(), ResponsesRequestError> {
    if model.is_empty() || model.len() > 256 {
        return Err(ResponsesRequestError::InvalidModel);
    }
    if model.bytes().any(|byte| byte <= b' ' || byte == 0x7f) {
        return Err(ResponsesRequestError::InvalidModel);
    }
    Ok(())
}

/// Default replay bounds for Grok Responses encoding.
#[must_use]
pub const fn replay_limits() -> ReplayLimits {
    ReplayLimits {
        tool_calls: MAX_TOOL_CALLS,
        tool_identity_bytes: MAX_TOOL_IDENTITY_BYTES,
        tool_arguments_bytes: MAX_TOOL_ARGUMENTS_BYTES,
        provider_state_bytes: MAX_PROVIDER_STATE_BYTES,
    }
}

/// Writes one Grok Responses request body.
///
/// # Errors
///
/// Returns [`ResponsesRequestError`] when the model or conversation cannot be
/// encoded.
pub fn build_request(request: &ResponsesRequestData<'_>) -> Result<String, ResponsesRequestError> {
    validate_model(request.model)?;
    write_responses_body(request, 256, replay_limits(), true, true)
}

/// Whether a Grok subscription account id is safe to put on the wire.
#[must_use]
pub fn valid_subscription_account(account_id: &str) -> bool {
    CredentialAccountId::parse(account_id).is_ok()
}

fn partition_messages(messages: &[Message]) -> (Vec<Message>, Vec<Message>) {
    let mut instructions = Vec::new();
    let mut conversation = Vec::new();
    for message in messages {
        if matches!(message, Message::System { .. }) {
            instructions.push(message.clone());
        } else {
            conversation.push(message.clone());
        }
    }
    (instructions, conversation)
}

fn grok_credential_lease<'a>(
    credential: Option<&'a trogonai_harness_types::Credential>,
    source: CredentialSource,
    account_id: Option<&'a CredentialAccountId>,
) -> Result<CredentialLease<'a>, ProviderError> {
    if source == CredentialSource::HostManaged {
        return Ok(CredentialLease::HostManaged);
    }
    let Some(secret) = credential else {
        return Err(ProviderError::Unauthorized(
            "no Grok subscription credential resolved yet".to_owned(),
        ));
    };
    Ok(CredentialLease::Direct(DirectCredentialLease {
        secret: Some(secret),
        source: Some(source),
        account_id,
        tenant_context: None,
    }))
}

/// A [`StreamProvider`] for the xAI Grok Responses route.
#[derive(Debug, Clone)]
pub struct GrokStreamProvider<T> {
    transport: T,
    credential: Arc<dyn CredentialSeam>,
    account_id: Option<CredentialAccountId>,
    source: CredentialSource,
    session: Option<String>,
    client_version: Option<String>,
    endpoint_override: Option<String>,
    capture: Option<usize>,
    stall: Option<StallWindow>,
}

impl<T> GrokStreamProvider<T> {
    /// Builds a provider that sends through `transport` with `credential`.
    #[must_use]
    pub fn new(transport: T, credential: impl CredentialSeam + 'static, source: CredentialSource) -> Self {
        Self {
            transport,
            credential: Arc::new(credential),
            account_id: None,
            source,
            session: None,
            client_version: None,
            endpoint_override: None,
            capture: None,
            stall: None,
        }
    }

    /// Names the subscription account on each request.
    #[must_use]
    pub fn with_account_id(mut self, account_id: CredentialAccountId) -> Self {
        self.account_id = Some(account_id);
        self
    }

    /// Tags requests so Grok can keep one conversation on one route.
    #[must_use]
    pub fn with_session_affinity(mut self, session: impl Into<String>) -> Self {
        let session = session.into();
        self.session = (!session.is_empty()).then_some(session);
        self
    }

    /// Sends the client version header subscription routes expect.
    #[must_use]
    pub fn with_client_version(mut self, version: impl Into<String>) -> Self {
        self.client_version = Some(version.into());
        self
    }

    /// Sends requests to a loopback override instead of production.
    #[must_use]
    pub fn with_endpoint_override(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint_override = Some(endpoint.into());
        self
    }

    /// Ends a response body that stays silent past `window` on requests without their own deadline.
    #[must_use]
    pub fn with_stall_window(mut self, window: StallWindow) -> Self {
        self.stall = Some(window);
        self
    }

    /// Remembers at most `bytes` of assistant text while the stream is read.
    #[must_use]
    pub const fn capturing_at_most(mut self, bytes: usize) -> Self {
        self.capture = Some(bytes);
        self
    }
}

fn map_transport_error(error: HttpError) -> ProviderError {
    match error {
        HttpError::Cancelled => ProviderError::Cancelled,
        HttpError::InvalidRequest(message) => ProviderError::BadRequest(message),
        HttpError::Timeout => ProviderError::Transport {
            message: "xAI Grok did not answer in time".to_owned(),
            failure: trogonai_harness_contracts::provider::NetworkFailure {
                cause: trogonai_harness_contracts::provider::NetworkFailureCause::TransportInterrupted,
                delivery: trogonai_harness_contracts::provider::Delivery::PossiblySent,
            },
        },
        HttpError::StreamStalled => ProviderError::Transport {
            message: "the xAI Grok stream stalled".to_owned(),
            failure: trogonai_harness_contracts::provider::NetworkFailure {
                cause: trogonai_harness_contracts::provider::NetworkFailureCause::StreamStalled,
                delivery: trogonai_harness_contracts::provider::Delivery::PossiblySent,
            },
        },
        HttpError::Transport {
            message,
            possibly_delivered,
        } => ProviderError::Transport {
            message,
            failure: trogonai_harness_contracts::provider::NetworkFailure {
                cause: trogonai_harness_contracts::provider::NetworkFailureCause::TransportInterrupted,
                delivery: if possibly_delivered {
                    trogonai_harness_contracts::provider::Delivery::PossiblySent
                } else {
                    trogonai_harness_contracts::provider::Delivery::DefinitelyUnsent
                },
            },
        },
    }
}

/// Sends one prepared Grok Responses body and returns its event stream.
#[allow(clippy::too_many_arguments)]
pub async fn stream_prepared<T: HttpTransport>(
    transport: &T,
    model: &str,
    payload: &str,
    auth: &GrokRequestAuth,
    session_id: Option<&str>,
    client_version: Option<&str>,
    endpoint_override: Option<&str>,
    cancel: &CancelToken,
    content_capture: Option<usize>,
) -> Result<EventStream, ProviderError> {
    stream_prepared_watched(
        transport,
        model,
        payload,
        auth,
        session_id,
        client_version,
        endpoint_override,
        cancel,
        content_capture,
        None,
    )
    .await
}

/// Like [`stream_prepared`], ending a body that stays silent for the whole `stall` window.
#[allow(clippy::too_many_arguments)]
pub async fn stream_prepared_watched<T: HttpTransport>(
    transport: &T,
    model: &str,
    payload: &str,
    auth: &GrokRequestAuth,
    session_id: Option<&str>,
    client_version: Option<&str>,
    endpoint_override: Option<&str>,
    cancel: &CancelToken,
    content_capture: Option<usize>,
    stall: Option<StallWindow>,
) -> Result<EventStream, ProviderError> {
    let endpoint = resolve_responses_endpoint(endpoint_override)
        .map_err(|_| ProviderError::BadRequest("the end-to-end Grok responses URL must be loopback HTTP".into()))?;
    let mut http = responses_post(endpoint, payload);
    if let Some(authorization) = &auth.authorization {
        http = http.header("authorization", authorization);
    }
    for (name, value) in build_stream_headers(auth, model, session_id, client_version) {
        http = http.header(name, value);
    }
    let response = until_cancelled(cancel, async {
        match &stall {
            Some(window) => window.head_within_budget(transport.send(http)).await,
            None => transport.send(http).await,
        }
    })
    .await?
    .map_err(map_transport_error)?;
    if !response.is_success() {
        let detail = until_cancelled(cancel, read_error_body(response.body, MAX_ERROR_BODY_BYTES)).await?;
        return Err(provider_error_for_response(HttpStatus::new(response.status), &detail));
    }
    Ok(decode_responses_stream(
        response.body,
        cancel.clone(),
        stream_limits(),
        MAX_SSE_LINE_BYTES,
        Some(MAX_SSE_AGGREGATE_BYTES),
        content_capture,
        stall,
    ))
}

#[async_trait]
impl<T: HttpTransport> StreamProvider for GrokStreamProvider<T> {
    async fn premium_latency_capability(
        &self,
        _model: &ModelId,
        _routing: &trogonai_harness_types::ProviderRouting,
    ) -> Result<trogonai_harness_types::service_tier::PremiumLatencyCapability, ProviderError> {
        Ok(trogonai_harness_types::service_tier::PremiumLatencyCapability::Unsupported)
    }

    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        if !matches!(
            self.source,
            CredentialSource::HostManaged | CredentialSource::GrokSubscription
        ) {
            return Err(ProviderError::Unauthorized(
                "xAI Grok requires a Grok subscription credential".to_owned(),
            ));
        }
        if self.source != CredentialSource::HostManaged {
            let account = self
                .account_id
                .as_ref()
                .map(CredentialAccountId::as_str)
                .ok_or_else(|| ProviderError::Unauthorized("xAI Grok requires a subscription account id".to_owned()))?;
            if !valid_subscription_account(account) {
                return Err(ProviderError::Unauthorized(
                    "the Grok subscription account id is invalid".to_owned(),
                ));
            }
        }
        validate_model(request.model.as_str())
            .map_err(|_| ProviderError::BadRequest("invalid xAI Grok model".to_owned()))?;
        let (instructions, messages) = partition_messages(&request.messages);
        let request_data = ResponsesRequestData {
            model: request.model.as_str(),
            instructions: &instructions,
            messages: &messages,
            tools: &request.tools,
            selected_dynamic: &request.selected_dynamic,
            tool_choice: request.tool_choice.clone(),
            provider_options: request.options.provider.clone(),
            max_output_tokens: request.options.max_output_tokens,
        };
        let payload = build_request(&request_data).map_err(|error| ProviderError::BadRequest(error.to_string()))?;
        let credential = self.credential.credential();
        let lease = grok_credential_lease(credential.as_ref(), self.source, self.account_id.as_ref())?;
        let auth = request_auth_headers(lease);
        let cancel = CancelToken::new();
        stream_prepared_watched(
            &self.transport,
            request.model.as_str(),
            &payload,
            &auth,
            self.session.as_deref(),
            self.client_version.as_deref(),
            self.endpoint_override.as_deref(),
            &cancel,
            self.capture,
            if request.options.deadline.is_none() {
                self.stall.clone()
            } else {
                None
            },
        )
        .await
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

impl<T: HttpTransport> GrokStreamProvider<T> {
    /// Applies subscription billing to one completion when usage was reported.
    pub fn attach_subscription_billing(
        completion: &mut trogonai_harness_types::ProviderCompletion,
        model: &str,
        created_at_ms: i64,
    ) {
        if let Some(billing) = build_subscription_billing(
            trogonai_harness_types::provider::ProviderId::Grok,
            model,
            created_at_ms,
            &completion.usage,
        ) {
            completion.billing = Some(billing);
        }
    }
}

#[cfg(test)]
mod tests;
