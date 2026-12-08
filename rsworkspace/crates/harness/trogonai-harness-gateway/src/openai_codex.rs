//! OpenAI Codex subscription Responses transport.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_auth::chatgpt_oauth::extract_account_id;
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamProvider};
use trogonai_harness_host::http::{HttpError, HttpTransport};
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::{
    CredentialAccountId, CredentialLease, CredentialSource, DirectCredentialLease, HttpStatus, ModelId,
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
    MAX_TOOL_IDENTITY_BYTES, RESPONSES_URL_ENV, TRANSFER_BUFFER_BYTES,
};

/// SSE and replay bounds checked while one Codex stream is read.
#[derive(Debug, Clone, Copy)]
pub struct CodexLimits {
    /// The largest total SSE payload one turn may carry.
    pub aggregate_bytes: usize,
    /// The most SSE events one turn may process.
    pub events: usize,
    /// The most tool calls one assistant message may carry.
    pub tool_calls: usize,
    /// The longest tool identity the wire accepts.
    pub tool_identity_bytes: usize,
    /// The largest arguments document one call may carry.
    pub tool_arguments_bytes: usize,
    /// The largest provider replay blob one message may carry.
    pub provider_state_bytes: usize,
}

impl Default for CodexLimits {
    fn default() -> Self {
        Self {
            aggregate_bytes: MAX_SSE_AGGREGATE_BYTES,
            events: MAX_SSE_EVENTS,
            tool_calls: MAX_TOOL_CALLS,
            tool_identity_bytes: MAX_TOOL_IDENTITY_BYTES,
            tool_arguments_bytes: MAX_TOOL_ARGUMENTS_BYTES,
            provider_state_bytes: MAX_PROVIDER_STATE_BYTES,
        }
    }
}

impl CodexLimits {
    /// The replay bounds this limit set applies while encoding input.
    #[must_use]
    pub const fn replay_limits(self) -> ReplayLimits {
        ReplayLimits {
            tool_calls: self.tool_calls,
            tool_identity_bytes: self.tool_identity_bytes,
            tool_arguments_bytes: self.tool_arguments_bytes,
            provider_state_bytes: self.provider_state_bytes,
        }
    }
}

/// Why a Codex responses URL could not be resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CodexEndpointError {
    /// An end-to-end override was not a loopback HTTP URL.
    #[error("the end-to-end Codex responses URL must be loopback HTTP")]
    InvalidE2EEndpoint,
}

/// Resolves the Codex responses endpoint, honoring a loopback override when set.
///
/// # Errors
///
/// Returns [`CodexEndpointError`] when an override is present but not loopback HTTP.
pub fn resolve_responses_endpoint(override_url: Option<&str>) -> Result<String, CodexEndpointError> {
    if let Some(raw) = override_url {
        return ChatUrl::from_override(raw)
            .ok_or(CodexEndpointError::InvalidE2EEndpoint)
            .map(|endpoint| endpoint.as_str().to_owned());
    }
    Ok(DEFAULT_RESPONSES_ENDPOINT.to_owned())
}

/// Why Codex request auth could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CodexAuthError {
    /// The subscription account id was missing or invalid.
    #[error("the ChatGPT subscription account id is invalid")]
    InvalidAccount,
}

/// Authorization headers one Codex stream request may carry.
#[derive(Debug, Default)]
pub struct CodexRequestAuth {
    /// The bearer token, when the runtime holds one locally.
    pub authorization: Option<String>,
    /// The ChatGPT account id, when subscription headers apply.
    pub account_id: Option<String>,
}

/// Builds Codex authorization headers for one stream request.
///
/// Host-managed requests omit both fields because the host authorizes outside trogonai.
///
/// # Errors
///
/// Returns [`CodexAuthError`] when a direct credential lacks a valid account id.
pub fn request_auth_headers(lease: CredentialLease<'_>) -> Result<CodexRequestAuth, CodexAuthError> {
    match lease {
        CredentialLease::HostManaged => Ok(CodexRequestAuth::default()),
        CredentialLease::Direct(direct) => {
            let Some(secret) = direct.secret else {
                return Ok(CodexRequestAuth::default());
            };
            let authorization = format!("Bearer {}", secret.expose());
            let account_id = if let Some(account) = direct.account_id {
                account.as_str().to_owned()
            } else {
                extract_account_id(secret.expose()).map_err(|_| CodexAuthError::InvalidAccount)?
            };
            CredentialAccountId::parse(&account_id).map_err(|_| CodexAuthError::InvalidAccount)?;
            Ok(CodexRequestAuth {
                authorization: Some(authorization),
                account_id: Some(account_id),
            })
        }
    }
}

/// Extra HTTP headers one Codex SSE request carries beyond authorization.
#[must_use]
pub fn build_stream_headers(auth: &CodexRequestAuth, session_id: Option<&str>) -> Vec<(&'static str, String)> {
    let mut headers = Vec::new();
    if let Some(account_id) = auth.account_id.as_deref() {
        headers.push(("chatgpt-account-id", account_id.to_owned()));
    }
    headers.push(("originator", "trogonai".to_owned()));
    headers.push(("OpenAI-Beta", "responses=experimental".to_owned()));
    headers.push(("accept", "text/event-stream".to_owned()));
    if let Some(session_id) = session_id.filter(|value| !value.is_empty()) {
        headers.push(("session-id", session_id.to_owned()));
        headers.push(("x-client-request-id", session_id.to_owned()));
    }
    headers
}

/// Classifies one Codex HTTP status the way [`stream_prepared`] does.
#[must_use]
pub const fn classify_failure(status: HttpStatus) -> StreamFailureKind {
    failure_kind(status)
}

/// Why one Codex Responses SSE body could not be consumed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CodexSseError {
    /// One SSE event exceeded the line budget.
    #[error("OpenAI Codex SSE event is too large")]
    EventTooLarge,
    /// The SSE stream exceeded an aggregate budget.
    #[error("OpenAI Codex SSE stream exceeded a resource limit")]
    ResourceLimitExceeded,
    /// One SSE data payload was not JSON.
    #[error("OpenAI Codex SSE event is invalid")]
    InvalidEvent,
    /// The stream ended before a terminal event.
    #[error("OpenAI Codex stream ended before completion")]
    StreamIncomplete,
    /// Too many tool calls or an identity was too long.
    #[error("OpenAI Codex tool call limit exceeded")]
    ToolCallLimitExceeded,
    /// Tool arguments exceeded the configured limit.
    #[error("OpenAI Codex tool arguments are too large")]
    ToolArgumentsTooLarge,
    /// Cancellation was observed before the stream finished.
    #[error("OpenAI Codex stream cancelled")]
    Cancelled,
    /// Any other reduction failure.
    #[error("OpenAI Codex SSE reduction failed")]
    Other,
}

/// Maps a shared reducer failure to the Codex-specific error set.
#[must_use]
pub fn map_reducer_error(error: ReducerError) -> CodexSseError {
    match error {
        ReducerError::EventTooLarge => CodexSseError::EventTooLarge,
        ReducerError::InvalidEvent => CodexSseError::InvalidEvent,
        ReducerError::StreamIncomplete => CodexSseError::StreamIncomplete,
        ReducerError::ToolCallLimitExceeded => CodexSseError::ToolCallLimitExceeded,
        ReducerError::ToolArgumentsTooLarge => CodexSseError::ToolArgumentsTooLarge,
        ReducerError::ResourceLimitExceeded | ReducerError::StreamTooLarge => CodexSseError::ResourceLimitExceeded,
        ReducerError::Cancelled => CodexSseError::Cancelled,
        _ => CodexSseError::Other,
    }
}

impl CodexLimits {
    /// The stream limits this Codex limit set applies while reading SSE.
    #[must_use]
    pub const fn stream_limits(self) -> StreamLimits {
        StreamLimits {
            aggregate_bytes: self.aggregate_bytes,
            count_json_bytes: true,
            events: self.events,
            tool_calls: self.tool_calls,
            tool_identity_bytes: self.tool_identity_bytes,
            tool_arguments_bytes: self.tool_arguments_bytes,
            provider_state_bytes: self.provider_state_bytes,
        }
    }
}

/// Reads one Codex Responses SSE body into a completion.
///
/// # Errors
///
/// Returns [`CodexSseError`] when framing or reduction fails.
pub fn consume_sse<S: SseSource>(
    source: &mut S,
    cancel: &CancelToken,
    sink: &mut dyn ResponsesStreamSink,
    content_capture_limit: Option<usize>,
    limits: CodexLimits,
) -> Result<ProviderCompletion, CodexSseError> {
    consume_responses_sse(
        source,
        cancel,
        sink,
        content_capture_limit,
        limits.stream_limits(),
        MAX_SSE_LINE_BYTES,
        None,
    )
    .map_err(map_consume_error)
}

fn map_consume_error(error: ConsumeResponsesSseError) -> CodexSseError {
    match error {
        ConsumeResponsesSseError::Reducer(reducer) => map_reducer_error(reducer),
        ConsumeResponsesSseError::Sse(sse) => match sse {
            crate::sse::SseError::Cancelled => CodexSseError::Cancelled,
            crate::sse::SseError::EventTooLarge => CodexSseError::EventTooLarge,
            crate::sse::SseError::StreamTooLarge => CodexSseError::ResourceLimitExceeded,
            crate::sse::SseError::ReadFailed => CodexSseError::Other,
        },
    }
}

/// Checks one Codex model name before a request is encoded or sent.
///
/// # Errors
///
/// Returns [`ResponsesRequestError::InvalidModel`] when the name is empty, too
/// long, or carries control bytes.
pub fn validate_model(model: &str) -> Result<(), ResponsesRequestError> {
    if model.is_empty() || model.len() > 1024 {
        return Err(ResponsesRequestError::InvalidModel);
    }
    if model.bytes().any(|byte| byte <= b' ' || byte == 0x7f) {
        return Err(ResponsesRequestError::InvalidModel);
    }
    Ok(())
}

/// Writes one Codex Responses request body.
///
/// # Errors
///
/// Returns [`ResponsesRequestError`] when the model or conversation cannot be
/// encoded.
pub fn build_request(request: &ResponsesRequestData<'_>) -> Result<String, ResponsesRequestError> {
    validate_model(request.model)?;
    write_responses_body(request, 1024, CodexLimits::default().replay_limits(), false, false)
}

/// A [`StreamProvider`] for the ChatGPT Codex Responses route.
#[derive(Debug, Clone)]
pub struct CodexStreamProvider<T> {
    transport: T,
    credential: Arc<dyn CredentialSeam>,
    account_id: Option<CredentialAccountId>,
    source: CredentialSource,
    session: Option<String>,
    endpoint_override: Option<String>,
    capture: Option<usize>,
    stall: Option<StallWindow>,
}

impl<T> CodexStreamProvider<T> {
    /// Builds a provider that sends through `transport` with `credential`.
    #[must_use]
    pub fn new(transport: T, credential: impl CredentialSeam + 'static, source: CredentialSource) -> Self {
        Self {
            transport,
            credential: Arc::new(credential),
            account_id: None,
            source,
            session: None,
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

    /// Tags requests so Codex can keep one conversation on one route.
    #[must_use]
    pub fn with_session_affinity(mut self, session: impl Into<String>) -> Self {
        let session = session.into();
        self.session = (!session.is_empty()).then_some(session);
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

fn codex_credential_lease<'a>(
    credential: Option<&'a trogonai_harness_types::Credential>,
    source: CredentialSource,
    account_id: Option<&'a CredentialAccountId>,
) -> Result<CredentialLease<'a>, ProviderError> {
    if source == CredentialSource::HostManaged {
        return Ok(CredentialLease::HostManaged);
    }
    let Some(secret) = credential else {
        return Err(ProviderError::Unauthorized(
            "no ChatGPT subscription credential resolved yet".to_owned(),
        ));
    };
    Ok(CredentialLease::Direct(DirectCredentialLease {
        secret: Some(secret),
        source: Some(source),
        account_id,
        tenant_context: None,
    }))
}

/// Sends one prepared Codex Responses body and returns its event stream.
#[allow(clippy::too_many_arguments)]
pub async fn stream_prepared<T: HttpTransport>(
    transport: &T,
    payload: &str,
    auth: &CodexRequestAuth,
    session_id: Option<&str>,
    endpoint_override: Option<&str>,
    cancel: &CancelToken,
    limits: CodexLimits,
    content_capture: Option<usize>,
) -> Result<EventStream, ProviderError> {
    stream_prepared_watched(
        transport,
        payload,
        auth,
        session_id,
        endpoint_override,
        cancel,
        limits,
        content_capture,
        None,
    )
    .await
}

/// Like [`stream_prepared`], ending a body that stays silent for the whole `stall` window.
#[allow(clippy::too_many_arguments)]
pub async fn stream_prepared_watched<T: HttpTransport>(
    transport: &T,
    payload: &str,
    auth: &CodexRequestAuth,
    session_id: Option<&str>,
    endpoint_override: Option<&str>,
    cancel: &CancelToken,
    limits: CodexLimits,
    content_capture: Option<usize>,
    stall: Option<StallWindow>,
) -> Result<EventStream, ProviderError> {
    let endpoint = resolve_responses_endpoint(endpoint_override)
        .map_err(|_| ProviderError::BadRequest("the end-to-end Codex responses URL must be loopback HTTP".into()))?;
    let mut http = responses_post(endpoint, payload);
    if let Some(authorization) = &auth.authorization {
        http = http.header("authorization", authorization);
    }
    for (name, value) in build_stream_headers(auth, session_id) {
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
        limits.stream_limits(),
        MAX_SSE_LINE_BYTES,
        None,
        content_capture,
        stall,
    ))
}

fn map_transport_error(error: HttpError) -> ProviderError {
    match error {
        HttpError::Cancelled => ProviderError::Cancelled,
        HttpError::InvalidRequest(message) => ProviderError::BadRequest(message),
        HttpError::Timeout => ProviderError::Transport {
            message: "OpenAI Codex did not answer in time".to_owned(),
            failure: trogonai_harness_contracts::provider::NetworkFailure {
                cause: trogonai_harness_contracts::provider::NetworkFailureCause::TransportInterrupted,
                delivery: trogonai_harness_contracts::provider::Delivery::PossiblySent,
            },
        },
        HttpError::StreamStalled => ProviderError::Transport {
            message: "the OpenAI Codex stream stalled".to_owned(),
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

#[async_trait]
impl<T: HttpTransport> StreamProvider for CodexStreamProvider<T> {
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
            CredentialSource::HostManaged | CredentialSource::ChatgptSubscription
        ) {
            return Err(ProviderError::Unauthorized(
                "OpenAI Codex requires a ChatGPT subscription credential".to_owned(),
            ));
        }
        validate_model(request.model.as_str())
            .map_err(|_| ProviderError::BadRequest("invalid OpenAI Codex model".to_owned()))?;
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
        let lease = codex_credential_lease(credential.as_ref(), self.source, self.account_id.as_ref())?;
        let auth = request_auth_headers(lease)
            .map_err(|_| ProviderError::Unauthorized("the ChatGPT subscription account id is invalid".to_owned()))?;
        let cancel = CancelToken::new();
        stream_prepared_watched(
            &self.transport,
            &payload,
            &auth,
            self.session.as_deref(),
            self.endpoint_override.as_deref(),
            &cancel,
            CodexLimits::default(),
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

impl<T: HttpTransport> CodexStreamProvider<T> {
    /// Applies subscription billing to one completion when usage was reported.
    pub fn attach_subscription_billing(
        completion: &mut trogonai_harness_types::ProviderCompletion,
        model: &str,
        created_at_ms: i64,
    ) {
        if let Some(billing) = build_subscription_billing(
            trogonai_harness_types::provider::ProviderId::Codex,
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
